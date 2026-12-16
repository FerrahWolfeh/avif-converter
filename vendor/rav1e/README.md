# rav1e, vendored and pruned for avif-converter

This is [rav1e](https://github.com/xiph/rav1e) 0.8.1 (BSD-2-Clause, see
`LICENSE` and `PATENTS`), copied from crates.io in commit `0774465` and
changed for avif-converter, which encodes still images only. Upstream rav1e
is in maintenance mode, so this copy is ours to change; `git diff 0774465 --
vendor/rav1e` shows everything we did.

Changes are marked `avif-converter:` in the code. In short:

- Removed: the `rav1e`/`rav1e-ch` binaries, the C API, the channel API,
  serde and wasm support, the debug dumps (`dump_lookahead_data`,
  `desync_finder`, `check_asm`), the encode/decode tests against
  libaom/dav1d, fuzzing, and the ARM assembly (aarch64 uses the Rust code).
- Removed the video encoder: `Context` encodes exactly one key frame with
  a reduced still picture header. Gone are the lookahead, scene detection,
  rate control, temporal RDO, film grain, HDR metadata, reference frames,
  motion estimation and compensation, the inter mode decision, and their
  assembly (SAD, MC).
- Added: per-superblock progress, a live preview hook, and parallel CDEF,
  deblocking and frame setup.

The x86-64 assembly stays: it is where the speed is. Unit tests run with
`cargo test -p rav1e --release --lib`. Any change must keep avif-converter's
output byte-identical unless it is meant to change it.
