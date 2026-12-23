# ssimulacra2, vendored for avif-converter

[ssimulacra2](https://github.com/rust-av/ssimulacra2) 0.5.1 (BSD-2-Clause,
see `LICENSE`), copied from crates.io. The crate only gives the score;
avif-converter also shows where it comes from.

Changes are marked `avif-converter:` in the code:

- Added: `compute_frame_ssimulacra2_with_map`, which also returns how much
  each place takes from the score, and `local_score`. This map is our own
  reading of the metric, not part of SSIMULACRA 2.
- Removed: benchmarks and the test against reference images, which the
  published crate doesn't include.

The score itself must stay the same as upstream's.
