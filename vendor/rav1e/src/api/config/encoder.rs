// Copyright (c) 2020-2022, The rav1e contributors. All rights reserved
//
// This source code is subject to the terms of the BSD 2 Clause License and
// the Alliance for Open Media Patent License 1.0. If the BSD 2 Clause License
// was not distributed with this source code in the LICENSE file, you can
// obtain it at www.aomedia.org/license/software. If the Alliance for Open
// Media Patent License 1.0 was not distributed with this source code in the
// PATENTS file, you can obtain it at www.aomedia.org/license/patent.

use crate::api::color::*;
use crate::api::SpeedSettings;
use crate::encoder::Tune;

use std::fmt;


/// Encoder settings which impact the produced bitstream.
#[derive(Clone, Debug)]
pub struct EncoderConfig {
  // output size
  /// Width of the frames in pixels.
  pub width: usize,
  /// Height of the frames in pixels.
  pub height: usize,

  // data format and ancillary color information
  /// Bit depth.
  pub bit_depth: usize,
  /// Chroma subsampling.
  pub chroma_sampling: ChromaSampling,
  /// Chroma sample position.
  pub chroma_sample_position: ChromaSamplePosition,
  /// Pixel value range.
  pub pixel_range: PixelRange,
  /// Content color description (primaries, transfer characteristics, matrix).
  pub color_description: Option<ColorDescription>,

  /// AV1 level index to target (0-31).
  /// If None, allow the encoder to decide.
  /// Currently, rav1e is unable to guarantee that the output bitstream
  /// meets the rate limitations of the specified level.
  pub level_idx: Option<u8>,

  // encoder configuration
  /// The base quantizer to use.
  pub quantizer: usize,
  /// Metric to tune the quality for.
  pub tune: Tune,
  /// Number of tiles horizontally. Must be a power of two.
  ///
  /// Overridden by [`tiles`], if present.
  ///
  /// [`tiles`]: #structfield.tiles
  pub tile_cols: usize,
  /// Number of tiles vertically. Must be a power of two.
  ///
  /// Overridden by [`tiles`], if present.
  ///
  /// [`tiles`]: #structfield.tiles
  pub tile_rows: usize,
  /// Total number of tiles desired.
  ///
  /// Encoder will try to optimally split to reach this number of tiles,
  /// rounded up. Overrides [`tile_cols`] and [`tile_rows`].
  ///
  /// [`tile_cols`]: #structfield.tile_cols
  /// [`tile_rows`]: #structfield.tile_rows
  pub tiles: usize,

  /// Settings which affect the encoding speed vs. quality trade-off.
  pub speed_settings: SpeedSettings,

  /// avif-converter: progress within a frame, for callers to display.
  pub progress: Option<std::sync::Arc<FrameProgress>>,

  /// avif-converter: reconstructed pixels while a frame is encoded.
  pub preview: Option<std::sync::Arc<dyn EncodePreview>>,
}

/// avif-converter: where the encoder is inside a frame. Updated from the
/// encoding threads with relaxed atomics; read it from anywhere.
#[derive(Debug, Default)]
pub struct FrameProgress {
  /// Superblocks (64×64) coded so far, across all tiles.
  pub superblocks: std::sync::atomic::AtomicUsize,
  /// The frame-wide pass running now: one of the `FrameProgress::*` stages.
  pub stage: std::sync::atomic::AtomicU8,
  /// avif-converter: set to true to abort the encode early.
  pub cancelled: std::sync::atomic::AtomicBool,
}

impl FrameProgress {
  /// Before tile coding: lookahead and frame setup.
  pub const PREPARING: u8 = 0;
  /// Coding superblocks, all tiles in parallel.
  pub const SUPERBLOCKS: u8 = 1;
  /// Deblocking filter: level search and filtering (whole frame).
  pub const DEBLOCK: u8 = 2;
  /// CDEF filter (whole frame).
  pub const CDEF: u8 = 3;
  /// Loop restoration filter (whole frame).
  pub const RESTORATION: u8 = 4;
  /// Filters done; writing the frame's bitstream.
  pub const WRITING: u8 = 5;
}

/// avif-converter: receives the reconstruction while a frame is encoded,
/// for a live preview.
///
/// Called from the encoding threads, several at once: copy what you need
/// and return; drop updates rather than wait, or the encoder waits too.
pub trait EncodePreview: Send + Sync + fmt::Debug {
  /// A superblock right after it was coded, before the loop filters.
  /// `x` and `y` are its luma position in the frame; edge superblocks are
  /// cropped to the frame.
  fn superblock(&self, x: usize, y: usize, planes: &[PreviewPlane<'_>]);

  /// The whole frame after a frame-wide pass: `stage` is the
  /// `FrameProgress` stage that just finished (`DEBLOCK`, `CDEF` or
  /// `RESTORATION`). Passes that don't run aren't reported.
  fn frame(&self, stage: u8, planes: &[PreviewPlane<'_>]);
}

/// avif-converter: a borrowed view of one plane (or part of one).
#[derive(Debug, Clone, Copy)]
pub struct PreviewPlane<'a> {
  /// The samples, from the top-left one.
  pub samples: PreviewSamples<'a>,
  /// Samples from one row to the next.
  pub stride: usize,
  /// Width in this plane's samples (chroma may be subsampled).
  pub width: usize,
  /// Height in this plane's samples.
  pub height: usize,
  /// Horizontal subsampling: 1 if this plane has half the luma width.
  pub xdec: usize,
  /// Vertical subsampling: 1 if this plane has half the luma height.
  pub ydec: usize,
}

/// avif-converter: 8-bit samples, or 10/12-bit ones stored in `u16`.
#[derive(Debug, Clone, Copy)]
pub enum PreviewSamples<'a> {
  /// 8-bit samples.
  U8(&'a [u8]),
  /// 10 or 12-bit samples.
  U16(&'a [u16]),
}

impl PreviewPlane<'_> {
  /// The sample at `(x, y)`, inside `width`×`height`.
  #[inline]
  pub fn get(&self, x: usize, y: usize) -> u16 {
    let i = y * self.stride + x;
    match self.samples {
      PreviewSamples::U8(s) => s[i].into(),
      PreviewSamples::U16(s) => s[i],
    }
  }
}

/// Default preset for `EncoderConfig`: it is a balance between quality and
/// speed. See [`with_speed_preset()`].
///
/// [`with_speed_preset()`]: struct.EncoderConfig.html#method.with_speed_preset
impl Default for EncoderConfig {
  fn default() -> Self {
    const DEFAULT_SPEED: u8 = 6;
    Self::with_speed_preset(DEFAULT_SPEED)
  }
}

impl EncoderConfig {
  /// This is a preset which provides default settings according to a speed
  /// value in the specific range 0–10. Each speed value corresponds to a
  /// different preset. See [`from_preset()`]. If the input value is greater
  /// than 10, it will result in the same settings as 10.
  ///
  /// [`from_preset()`]: struct.SpeedSettings.html#method.from_preset
  pub fn with_speed_preset(speed: u8) -> Self {
    EncoderConfig {
      width: 640,
      height: 480,

      bit_depth: 8,
      chroma_sampling: ChromaSampling::Cs420,
      chroma_sample_position: ChromaSamplePosition::Unknown,
      pixel_range: Default::default(),
      color_description: None,

      level_idx: None,

      quantizer: 100,
      tune: Tune::default(),
      tile_cols: 0,
      tile_rows: 0,
      tiles: 0,
      speed_settings: SpeedSettings::from_preset(speed),
      progress: None,
      preview: None,
    }
  }

  /// Is temporal RDO enabled ?
  #[inline]
  pub const fn temporal_rdo(&self) -> bool {
    // Note: This function is called frequently, unlike most other functions here.

    // `compute_distortion_scale` computes a scaling factor for the distortion
    // of an 8x8 block (4x4 blocks simply use the scaling of the enclosing 8x8
    // block). As long as distortion is always computed on <= 8x8 blocks, this
    // has the property that the scaled distortion of a 2Nx2N block is always
    // equal to the sum of the scaled distortions of the NxN sub-blocks it's
    // made of, this is a necessary property to be able to do RDO between
    // multiple partition sizes properly. Unfortunately, when tx domain
    // distortion is used, distortion is only known at the tx block level which
    // might be bigger than 8x8. So temporal RDO is always disabled in that case.
    !self.speed_settings.transform.tx_domain_distortion
  }
}
