# AVIF Converter - Project Context

## Project Overview

AVIF Converter (v2.0) is a Rust-based toolkit for converting, inspecting, comparing, and watching images in the AVIF format. It also ships the encoder and ComfyUI metadata handling as a library (`default-features = false`) and as a Python module (`python/`, built with maturin) for the ComfyUI node.

### Key Features

- **Batch Conversion**: Convert multiple images or entire directories (JPEG, PNG, WebP, BMP, AVIF)
- **Interactive TUI**: `ratatui` interface with live per-superblock progress and terminal preview (`kitty`, `sixel`, `iTerm2`, half blocks)
- **Comparison Viewer**: `egui`/`eframe` window (`compare` subcommand, `--view`, or `v` in the TUI) with slider, flip, amplified difference, SSIMULACRA 2 error map, and live encode view
- **Grid AVIF Support**: Splits oversized images into an AV1 `grid` of tiles (`--grid auto|off|<tile_size>`) so hardware decoders with size limits (e.g. Android) can open them
- **SSIMULACRA 2 Scoring**: Optional perceptual quality scoring (`--score` and in the viewer)
- **Scripting**: `--dry-run`, `--json`, `--no-tui` with progress on stderr, `--preset` (`~/.config/avif-converter/config.toml`), `completions`, `manpages`
- **File Watching**: Recursive directory watcher (`watch` subcommand) that auto-converts new images
- **ComfyUI Metadata**: Reads `prompt`/`workflow` JSON from PNGs or the Python binding and writes proper Exif (private IFD0 tags for ComfyUI frontend, `ImageDescription`/`Make`/`Model`/`UserComment`/dates) and XMP tags for photo managers like Immich
- **Source Metadata**: JPEG, WebP, PNG and AVIF sources keep their Exif, XMP and RGB ICC profile (AVIF its `nclx` colours too); the orientation (`irot`/`imir` in AVIF) is applied to the pixels
- **Retagging**: `retag` subcommand gives AVIFs from older versions the current ComfyUI metadata without re-encoding; reports only, unless given `--replace` or `--output-dir`
- **Naming & Safety**: Output naming strategies (`same`, `md5`, `sha256`, `blake2`, `random`), originals kept by default (`--replace` deletes), existing outputs refused by default (`--overwrite` replaces)
- **Early Cancellation**: Cooperative cancellation in the vendored `rav1e` loop (used by TUI `q` and Python `progress` callback exceptions)
- **Desktop Notifications**: Optional notifications upon completion (`-N`/`--notify`)

## Project Structure

```shell
src/
├── lib.rs            # Library crate root: `comfy` and `encoders`
├── main.rs           # CLI / TUI entry point
├── app/              # Interactive TUI (`ratatui`, tabs, settings, live preview)
├── cli/              # CLI definitions
│   ├── mod.rs        # Shared args & `EncodeArgs`
│   ├── convert.rs    # Default conversion flow (no subcommand)
│   ├── presets.rs    # `--preset`
│   └── commands/     # `watch`, `inspect`, `retag`, `compare`, `completions` and `manpages`
├── comfy/            # ComfyUI prompt graph extraction, TIFF/Exif and XMP writers
├── core/             # Conversion pipeline, output planning and `LivePreview`
├── encoders/         # AVIF encoder (rav1e backend, alpha bleeding, ISOBMFF muxer, thumbnails)
├── exif/             # Metadata carried over from the source (Exif, XMP, ICC, orientation, PNG text)
├── isobmff/          # ISOBMFF box parser, Exif reader and metadata rewriter
├── viewer/           # `egui` comparison window
├── decoder.rs        # AVIF decoder (single & grid, I400/I420/I422/I444) using `dav1d`
├── image_file.rs     # Image loading, alpha handling, encoding, atomic saving
├── metric.rs         # SSIMULACRA 2 scoring
├── name_fun.rs       # Output filename strategies
├── console.rs        # Desktop notifications
└── utils.rs          # File discovery and thread helpers

python/               # PyO3/maturin Python bindings (`avif_converter.encode`)
tests/                # Encoder output pinned byte for byte
packaging/fedora/     # RPM spec and build script (`build-rpm.sh [--install]`, builds in /mnt/ram)
vendor/ssimulacra2/   # Vendored ssimulacra2 with an error map
vendor/rav1e/         # Vendored & pruned still-image rav1e (patches marked `avif-converter:`)
```

## Building and Running

### Cargo Features

- `cli` (default): Command-line interface, TUI, image decoding/loading, SSIMULACRA 2 scoring
- `viewer` (default, implies `cli`): `egui`/`eframe` comparison window
- Library-only build: `default-features = false` (only `comfy` and `encoders`, used by `python/`)

### Build & Test Commands

```bash
# Development build
cargo build

# Release build
cargo build --release

# Run Rust tests (workspace excludes vendored rav1e)
cargo test -p avif-converter

# Check Python bindings crate
cargo check -p avif-converter-py

# Lint
cargo clippy --workspace --exclude rav1e --all-targets

# Format ONLY edited project files (never run plain `cargo fmt`: it reformats vendor/rav1e)
rustfmt src/path/to/file.rs
```

## Usage

```bash
# Convert a single file or directory (no subcommand)
avif-converter input.png
avif-converter /path/to/images/

# Custom quality, speed, bit depth, grid, and SSIMULACRA 2 score
avif-converter -q 85 -s 6 -d 10 --grid auto --score input.png

# Open the viewer live while encoding a single file
avif-converter --view input.png

# Compare an existing source image with its AVIF
avif-converter compare original.png output.avif

# Fix the metadata of old ComfyUI AVIFs: see what would change, then do it
avif-converter retag /path/to/avifs/
avif-converter retag --replace /path/to/avifs/

# Watch a directory for new images (options go after the subcommand)
avif-converter watch -q 80 /path/to/images/

# Delete originals after saving (--replace) or overwrite existing outputs (--overwrite)
avif-converter --replace --overwrite input.png
```

### Runtime Defaults

- Quality: 1–100 (default: `70`)
- Speed: 1–10 (default: `4`)
- Bit depth: 8, 10, 12 (default: `10`)
- Grid: `auto`
- Threads: `0` (all CPU cores)
- Name type: `same`

## Development Guidelines

- Keep all code, comments, commits, and UI text in English.
- **Do not run plain `cargo fmt`** — it reformats `vendor/rav1e/`. Run `rustfmt` only on specific files in `src/` and `python/src/`.
- Patches inside `vendor/rav1e/` are marked with `avif-converter:` comments. See `vendor/rav1e/README.md` for details.
- `SpeedTweaks::from_my_preset` (`src/encoders/avif/encode.rs`) depends on speed only. ravif's quality-dependent switches made files 2-4% bigger at equal SSIMULACRA 2; measure before bringing any back.
