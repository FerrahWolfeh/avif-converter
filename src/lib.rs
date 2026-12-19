//! The AVIF encoder (rav1e and our own muxer) as a library, without the
//! command line and TUI; build with `default-features = false` to leave
//! their dependencies out.

pub mod comfy;
pub mod encoders;
