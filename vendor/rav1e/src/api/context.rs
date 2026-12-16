// Copyright (c) 2020-2022, The rav1e contributors. All rights reserved
//
// This source code is subject to the terms of the BSD 2 Clause License and
// the Alliance for Open Media Patent License 1.0. If the BSD 2 Clause License
// was not distributed with this source code in the LICENSE file, you can
// obtain it at www.aomedia.org/license/software. If the Alliance for Open
// Media Patent License 1.0 was not distributed with this source code in the
// PATENTS file, you can obtain it at www.aomedia.org/license/patent.
#![deny(missing_docs)]

use std::sync::Arc;

use crate::api::config::*;
use crate::api::internal::encode_still;
use crate::frame::*;
use crate::util::Pixel;

/// avif-converter: the encoder for one still image, made by
/// [`Config::new_context`]. rav1e's frame queue, lookahead and rate control
/// are gone; [`encode`](Context::encode) codes a single key frame.
pub struct Context<T: Pixel> {
  pub(crate) config: Arc<EncoderConfig>,
  pub(crate) pool: Option<Arc<rayon::ThreadPool>>,
  phantom: std::marker::PhantomData<T>,
}

impl<T: Pixel> Context<T> {
  pub(crate) fn new(
    config: EncoderConfig, pool: Option<Arc<rayon::ThreadPool>>,
  ) -> Self {
    Context { config: Arc::new(config), pool, phantom: Default::default() }
  }

  /// Allocates and returns a new frame, of the configured size, to fill and
  /// pass to [`encode`](Context::encode).
  #[inline]
  pub fn new_frame(&self) -> Frame<T> {
    Frame::new(
      self.config.width,
      self.config.height,
      self.config.chroma_sampling,
    )
  }

  /// Encodes `frame` as a still picture and returns the AV1 data: a temporal
  /// delimiter, then the sequence header and the frame.
  pub fn encode(self, frame: Frame<T>) -> Vec<u8> {
    let config = self.config;
    let run = move || encode_still(&config, frame);

    match &self.pool {
      Some(pool) => pool.install(run),
      None => run(),
    }
  }
}
