# AVIF Converter - Project Context

## Project Overview

This is a Rust-based command-line tool for batch converting images to the AVIF format. The application supports converting various image formats (JPEG, PNG, WebP, BMP) to AVIF with customizable quality, speed, and bit depth settings.

### Key Features

- **Batch Conversion**: Convert multiple images or entire directories
- **File Watching**: Watch directories for new images and automatically convert them
- **Quality Control**: Adjustable quality (1-100) and speed (1-10) settings
- **Bit Depth Support**: 8, 10, or 12-bit encoding
- **Naming Options**: Multiple output file naming strategies (MD5, SHA256, Blake2, Random, Same)
- **Progress Tracking**: Visual progress bar and timing information
- **SSIM Analysis**: Optional SSIM/PSNR quality measurement (feature-gated)
- **Desktop Notifications**: Optional notifications upon completion

## Project Structure

```shell
src/
├── main.rs           # Entry point
├── cli/              # Command-line interface definitions
│   ├── mod.rs        # CLI arguments; encoding flags (EncodeArgs)
│   ├── convert.rs    # Converting: what runs when no command is given
│   └── commands/     # Commands: watch, compare
├── encoders/         # Image encoding implementations
│   └── avif/         # AVIF encoder with rav1e backend
├── decoders/         # Image decoding (referenced but not fully implemented)
├── image_file.rs     # Image file handling and metadata
├── name_fun.rs       # Output file naming strategies
├── utils.rs          # Utility functions (threading, file parsing, etc.)
├── console.rs        # Console output and notifications
└── exif.rs           # EXIF data handling
```

## Core Technologies

- **Rust**: Primary language
- **rav1e**: AV1 encoder for AVIF encoding
- **image crate**: Image format support (PNG, JPEG, WebP, BMP, AVIF)
- **clap**: Command-line argument parsing
- **notify**: File system watching
- **indicatif**: Progress bars
- **rayon**: Parallel processing (SSIM feature)

## Building and Running

### Dependencies

- Rust toolchain (edition 2021)
- Cargo package manager

### Build Commands

```bash
# Development build
cargo build

# Release build
cargo build --release

# Install locally
cargo install --path .
```

### Key Features Flags

- `ssim`: Enable SSIM/PSNR quality analysis (enabled by default)

## Usage

### Basic Conversion

```bash
# Convert a single file
avif-converter input.jpg

# Convert all images in a directory
avif-converter /path/to/images/

# Convert with custom quality and speed
avif-converter --quality 85 --speed 6 input.png
```

### Advanced Options

```bash
# Convert with specific bit depth (8, 10, or 12)
avif-converter --bit-depth 12 input.png

# Delete the originals once converted (they are kept by default)
avif-converter --replace input.jpg

# Use specific thread count
avif-converter --threads 4 /path/to/images/

# Watch directory for new files
avif-converter watch /path/to/images/
```

### Naming Strategies

- `--name-type same` (default): Use same name as input file
- `--name-type md5`: Hash output filename with MD5
- `--name-type sha256`: Hash output filename with SHA256
- `--name-type blake2`: Hash output filename with Blake2
- `--name-type random`: Generate random output filename

An existing file with the output's name is left alone (an error for that
image) unless it already holds the same AVIF; `--overwrite` writes over it.

## Development Guidelines

### Code Structure

1. **Modular Design**: Separate concerns into modules (CLI, encoding, file handling)
2. **Error Handling**: Use `color_eyre` for comprehensive error reporting
3. **Performance**: Utilize thread pools for parallel processing
4. **Safety**: Atomic operations for shared state in multithreaded contexts

### Testing

The project currently lacks explicit unit tests but has a comprehensive integration-style command structure.

### Logging

Uses the `log` and `env_logger` crates for debug and trace level logging.

## Key Implementation Details

### Encoding Process

1. Image files are loaded and decoded using the `image` crate
2. Images are processed with optional alpha channel handling
3. AVIF encoding is performed using the custom `rav1e`-based encoder
4. Output files are written atomically via temporary files
5. Optional original file removal after successful conversion

### Threading Model

- Uses `threadpool` crate for managing encoder threads
- Configurable thread count with automatic CPU core detection
- Thread priority settings for performance tuning

### File Watching

- Implemented using the `notify` crate
- Watches directories recursively for new image files
- Automatically converts newly added images

## Configuration

### Cargo.toml Features

- `ssim`: Enables SSIM/PSNR quality measurement features
- Default features include SSIM support

### Runtime Configuration

- Quality: 1-100 (default: 70)
- Speed: 1-10 (default: 4)
- Bit Depth: 8, 10, 12 (default: 10)
- Threads: Auto-detected CPU count (default: 0 for auto)
- Naming: same name as the input (default: same)

## Desktop Integration

### Services

- Includes `.desktop` files for GUI integration
- Supports desktop notifications via `notify-rust`
