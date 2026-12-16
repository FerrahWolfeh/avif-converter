// Copyright (c) 2018-2022, The rav1e contributors. All rights reserved
//
// This source code is subject to the terms of the BSD 2 Clause License and
// the Alliance for Open Media Patent License 1.0. If the BSD 2 Clause License
// was not distributed with this source code in the LICENSE file, you can
// obtain it at www.aomedia.org/license/software. If the Alliance for Open
// Media Patent License 1.0 was not distributed with this source code in the
// PATENTS file, you can obtain it at www.aomedia.org/license/patent.
#![deny(missing_docs)]

use crate::activity::ActivityMask;
use crate::api::EncoderConfig;
use crate::encoder::*;
use crate::frame::*;
use crate::rate::QuantizerParameters;
use crate::util::Pixel;
use std::sync::Arc;

/// avif-converter: encodes `frame` as a single key frame, the only frame
/// of the stream. This is what rav1e's frame queue did for the first frame
/// of a still picture, without the queue: the lookahead and the temporal RDO
/// it fed have no future frames to look at, so they leave every distortion
/// scale at 1 and are skipped.
pub(crate) fn encode_still<T: Pixel>(
  config: &Arc<EncoderConfig>, mut frame: Frame<T>,
) -> Vec<u8> {
  use crate::api::color::ChromaSampling;
  let EncoderConfig { width, height, chroma_sampling, .. } = **config;
  let planes = if chroma_sampling == ChromaSampling::Cs400 { 1 } else { 3 };
  for plane in frame.planes[..planes].iter_mut() {
    plane.pad(width, height);
  }
  let frame = Arc::new(frame);

  let seq = Arc::new(Sequence::new(config));
  let mut fi =
    FrameInvariants::new_key_frame(config.clone(), seq, 0);
  let mut fs = FrameState::new_with_frame(&fi, frame.clone());

  let mut log_isqrt_mean_scale = 0i64;
  if let Some(coded_data) = fi.coded_frame_data.as_mut() {
    if config.tune == Tune::Psychovisual {
      coded_data.activity_mask = ActivityMask::from_plane(&frame.planes[0]);
      coded_data.activity_mask.fill_scales(
        fi.sequence.bit_depth,
        &mut coded_data.activity_scales,
      );
      log_isqrt_mean_scale = coded_data.compute_spatiotemporal_scores();
    } else {
      coded_data.activity_mask = ActivityMask::default();
      log_isqrt_mean_scale = coded_data.compute_temporal_scores();
    }
  }

  let qps = QuantizerParameters::for_key_frame(
    config.quantizer as u8,
    config.bit_depth,
    config.chroma_sampling,
    log_isqrt_mean_scale,
  );
  fi.set_quantizers(&qps);

  let mut data = TEMPORAL_DELIMITER.to_vec();
  data.extend(encode_frame(&fi, &mut fs));
  data
}
