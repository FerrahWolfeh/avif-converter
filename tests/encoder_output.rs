//! The encoder's output, byte for byte, on a fixed set of generated images.
//! A refactor or a speed-up of `vendor/rav1e` must not change it. When a
//! change is meant to, check the new files and copy the hashes the failures
//! print.

use avif_converter::encoders::avif::encode::{Encoder, GridMode};
use imgref::Img;
use rgb::{RGB, RGBA};

/// Smooth areas, hard edges and texture, with integer maths only. The left
/// part is transparent, fading in across the middle.
fn picture(w: usize, h: usize) -> Vec<RGBA<u8>> {
    let mut noise = 0x2545_f491_u32;
    (0..w * h)
        .map(|i| {
            let (x, y) = (i % w, i / w);
            noise ^= noise << 13;
            noise ^= noise >> 17;
            noise ^= noise << 5;
            let grain = if y > h / 2 { (noise % 24) as usize } else { 0 };
            let edge = if (x / 23 + y / 17) % 5 == 0 { 90 } else { 0 };
            let alpha = (x * 512 / w).saturating_sub(128).min(255);
            RGBA::new(
                (x * 140 / w + edge + grain) as u8,
                (y * 200 / h + grain) as u8,
                (((x + y) % 97) + edge + grain) as u8,
                alpha as u8,
            )
        })
        .collect()
}

/// FNV-1a.
fn hash(data: &[u8]) -> u64 {
    data.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// The thread count sets the number of AV1 tiles, so it is fixed.
fn encoder(quality: f32, speed: u8, depth: u8) -> Encoder {
    Encoder::new()
        .with_quality(quality)
        .with_alpha_quality(quality)
        .with_speed(speed)
        .with_bit_depth(depth)
        .with_num_threads(4)
}

#[track_caller]
fn check(encoder: Encoder, (w, h): (usize, usize), alpha: bool, len: usize, want: u64) {
    let rgba = picture(w, h);
    let file = if alpha {
        encoder.encode_rgba(Img::new(&rgba[..], w, h))
    } else {
        let rgb: Vec<RGB<u8>> = rgba.iter().map(|p| p.rgb()).collect();
        encoder.encode_rgb(Img::new(&rgb[..], w, h))
    }
    .unwrap()
    .avif_file;
    let got = (file.len(), hash(&file));
    assert!(
        got == (len, want),
        "output changed: now {}, {:#018x}",
        got.0,
        got.1
    );
}

/// Odd on both sides.
const ODD: (usize, usize) = (333, 251);

macro_rules! outputs {
    ($($name:ident: $encoder:expr, $size:expr, $alpha:expr => $len:expr, $hash:expr;)*) => {
        $(#[test]
        fn $name() {
            check($encoder, $size, $alpha, $len, $hash);
        })*
    };
}

outputs! {
    q70_s4: encoder(70., 4, 10), ODD, false => 8632, 0xf68d_76ca_6caa_7083;
    q70_s4_alpha: encoder(70., 4, 10), ODD, true => 5856, 0x1ba1_fd8b_6ba9_490d;
    q85_s6: encoder(85., 6, 10), ODD, false => 13406, 0x6050_96d2_7bda_a873;
    q60_s2: encoder(60., 2, 10), (130, 97), false => 1307, 0x510d_6286_4399_ad98;
    q90_s8_alpha: encoder(90., 8, 10), ODD, true => 14880, 0xef1a_2fa9_e948_32b3;
    q70_s6_8bit_alpha: encoder(70., 6, 8), ODD, true => 7033, 0x017c_17fc_5835_2d62;
    q70_s6_12bit_alpha: encoder(70., 6, 12), ODD, true => 7104, 0xf5d2_53f2_2730_5059;
    q50_s10: encoder(50., 10, 10), ODD, false => 7759, 0x63ef_9f87_320b_5c6a;
    q70_s8_grid_alpha: encoder(70., 8, 10).with_grid(GridMode::MaxTile(512)), (700, 400), true => 21725, 0xadef_dbfd_b0fc_c182;
}
