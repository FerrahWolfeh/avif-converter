//! SSIMULACRA 2 score of an encode against its source.

use std::sync::Mutex;

use color_eyre::eyre::{eyre, Result};
use image::{DynamicImage, GenericImageView, Pixel};
use ssimulacra2::{compute_frame_ssimulacra2, ColorPrimaries, Rgb, TransferCharacteristic};

/// SSIMULACRA 2 of `encoded` against `source`, both sRGB. Roughly: 90 is
/// visually lossless, 70 high quality, 50 medium; it can go below 0.
///
/// Images with translucent pixels are scored composited on black and on
/// white, keeping the worse score (as libjxl's tool does), so colour hidden
/// under full transparency does not count.
pub fn ssimulacra2(source: &DynamicImage, encoded: &DynamicImage) -> Result<f64> {
    // One score at a time: it needs ~100 bytes per pixel (several GB for a
    // 25 MP image) and is already parallel inside, so running it on every
    // encoder thread at once only multiplies memory.
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    let _guard = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());

    let translucent =
        source.color().has_alpha() && source.pixels().any(|(_, _, p)| p.channels()[3] < 255);
    let backgrounds: &[f32] = if translucent { &[0.0, 1.0] } else { &[0.0] };

    let mut worst = f64::INFINITY;
    for &bg in backgrounds {
        let score = compute_frame_ssimulacra2(srgb(source, bg)?, srgb(encoded, bg)?)
            .map_err(|e| eyre!("SSIMULACRA 2: {e}"))?;
        worst = worst.min(score);
    }
    Ok(worst)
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
