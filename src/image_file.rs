use crate::encoders::avif::encode::Encoder;
use color_eyre::eyre::{bail, Result};
use image::{imageops::overlay, DynamicImage, ImageBuffer, ImageFormat, ImageReader as Reader};
use imgref::Img;
use log::debug;
use rgb::FromSlice;
use std::{
    fs::{self, File},
    io::{BufReader, Cursor, Read, Seek},
    path::{Path, PathBuf},
};

use crate::{exif::metadata_from_png, name_fun::Name};

#[derive(Debug, Clone)]
pub struct FileMetadata {
    pub path: PathBuf,
    pub filename: String,
    pub name: String,
    pub extension: String,
    pub size: u64,
}

#[derive(Debug, Clone)]
pub struct ImageFile {
    pub metadata: FileMetadata,
    pub exif_data: Vec<u8>,
    pub xmp_data: Vec<u8>,
    pub format: ImageFormat,
    pub bitmap: DynamicImage,
    pub encoded_data: Vec<u8>,
    pub height: u32,
    pub width: u32,
}

impl Drop for ImageFile {
    fn drop(&mut self) {
        // Explicitly clear large data structures on drop to aid memory management
        self.encoded_data.clear();
        self.exif_data.clear();
        self.xmp_data.clear();
    }
}

impl ImageFile {
    pub fn new_from_path(path: &Path) -> Result<Self> {
        debug!("Initializing file {path:?}");
        if let Some(ext) = path.extension() {
            let ext = ext.to_string_lossy().to_lowercase();
            if !(ext == "jpg"
                || ext == "png"
                || ext == "jpeg"
                || ext == "jfif"
                || ext == "webp"
                || ext == "bmp"
                || ext == "avif")
            {
                bail!("Unsupported image format");
            }
        } else {
            bail!("Invalid file extension");
        }

        Ok(Self {
            metadata: FileMetadata {
                path: path.to_path_buf(),
                filename: path.file_name().unwrap().to_string_lossy().to_string(),
                name: path.file_stem().unwrap().to_string_lossy().to_string(),
                extension: path.extension().unwrap().to_string_lossy().to_string(),
                size: path.metadata()?.len(),
            },
            exif_data: vec![],
            xmp_data: vec![],
            bitmap: DynamicImage::new_rgba8(0, 0),
            encoded_data: vec![],
            height: 0,
            width: 0,
            format: ImageFormat::Bmp,
        })
    }

    fn load_image_data_from_reader<R: Read + Seek>(
        &mut self,
        mut reader: R,
        format: ImageFormat,
        remove_alpha: bool,
    ) -> Result<()> {
        if format == ImageFormat::Png {
            let mut buffer = Vec::new();
            reader.read_to_end(&mut buffer)?;

            let png_reader = png::Decoder::new(Cursor::new(&buffer)).read_info()?;
            let info = png_reader.info();
            let metadata = metadata_from_png(info)?;
            self.exif_data = metadata.exif;
            self.xmp_data = metadata.xmp;
            drop(png_reader);

            let image_data = Reader::with_format(Cursor::new(buffer), ImageFormat::Png);
            let mut raw_image = image_data.decode()?;

            let (width, height) = (raw_image.width(), raw_image.height());

            if width < 32 {
                bail!("Image width too small for encode!");
            }

            if remove_alpha && raw_image.color().has_alpha() {
                debug!("Replacing transparent pixels with black");
                let mut black_square = ImageBuffer::new(width, height);

                for (_, _, pixel) in black_square.enumerate_pixels_mut() {
                    *pixel = image::Rgba([0, 0, 0, 255]);
                }

                overlay(&mut black_square, &raw_image, 0, 0);

                raw_image = DynamicImage::ImageRgba8(black_square);
            }

            self.bitmap = raw_image;
            self.format = format;
            self.width = width;
            self.height = height;

            return Ok(());
        }

        // For non-PNG images, use a generic reader
        let mut image_data = Reader::with_format(BufReader::new(reader), format);

        image_data.set_format(format);

        let mut raw_image = image_data.decode()?;

        let (width, height) = (raw_image.width(), raw_image.height());

        if width < 32 {
            bail!("Image width too small for encode!");
        }

        if remove_alpha && raw_image.color().has_alpha() {
            debug!("Replacing transparent pixels with black");
            let mut black_square = ImageBuffer::new(width, height);

            for (_, _, pixel) in black_square.enumerate_pixels_mut() {
                *pixel = image::Rgba([0, 0, 0, 255]);
            }

            overlay(&mut black_square, &raw_image, 0, 0);

            raw_image = DynamicImage::ImageRgba8(black_square);
        }

        self.bitmap = raw_image;
        self.format = format;
        self.width = width;
        self.height = height;

        Ok(())
    }

    pub fn load_image_data(&mut self, remove_alpha: bool) -> Result<()> {
        let image_file = File::open(&self.metadata.path)?;
        let img_reader = BufReader::new(image_file);
        let format = ImageFormat::from_extension(&self.metadata.extension).unwrap();
        self.load_image_data_from_reader(img_reader, format, remove_alpha)
    }

    pub fn is_loaded(&self) -> bool {
        !self.bitmap.as_bytes().is_empty()
    }

    /// Encodes the image with `encoder`, adding this file's Exif.
    pub fn convert_to_avif_stored(
        &mut self,
        mut encoder: Encoder,
        remove_alpha: bool,
    ) -> Result<u64> {
        if !self.is_loaded() {
            self.load_image_data(remove_alpha)?;
        }

        assert!(!self.bitmap.as_bytes().is_empty());

        if !self.exif_data.is_empty() {
            encoder = encoder.with_exif_data(self.exif_data.clone());
        }
        encoder = encoder.with_xmp_data(self.xmp_data.clone());

        self.encoded_data = if self.has_transparency() {
            debug!("{} has transparency, encoding alpha.", self.original_name());
            let rgba = self.bitmap.to_rgba8();
            let (w, h) = (self.width as usize, self.height as usize);
            encoder.encode_rgba(Img::new(rgba.as_rgba(), w, h))?
        } else {
            let rgb = self.bitmap.to_rgb8();
            let (w, h) = (self.width as usize, self.height as usize);
            encoder.encode_rgb(Img::new(rgb.as_rgb(), w, h))?
        }
        .avif_file;

        Ok(self.encoded_data.len() as u64)
    }

    /// Any pixel not fully opaque; otherwise the alpha channel is dropped.
    fn has_transparency(&self) -> bool {
        self.bitmap.color().has_alpha() && self.bitmap.to_rgba8().pixels().any(|p| p.0[3] != 255)
    }

    /// Writes the AVIF next to the source, or to `path` (a file, or a
    /// directory for it). An existing file there is left alone unless
    /// `overwrite`, or unless it already holds these bytes.
    pub fn save_avif(
        &self,
        path: Option<PathBuf>,
        name: Name,
        replace: bool,
        overwrite: bool,
    ) -> Result<PathBuf> {
        let fname = name.generate_name(self);
        let binding = self.metadata.path.canonicalize()?;
        let fpath = binding.parent().unwrap();
        let avif_name = fpath.join(format!("{fname}.avif"));

        let target_path = path.clone().map_or(avif_name, |p| {
            if p.is_dir() {
                p.join(format!("{fname}.avif"))
            } else {
                p
            }
        });

        let same_bytes = || fs::read(&target_path).is_ok_and(|d| d == self.encoded_data);
        if target_path.exists() && !overwrite && !same_bytes() {
            bail!(
                "{} already exists (--overwrite writes over it)",
                target_path.display()
            );
        }

        // Write a temporary file beside the target, then rename it over: the
        // target is never half written, and the rename stays on one
        // filesystem.
        let target_dir = match target_path.parent() {
            Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
            _ => PathBuf::from("."),
        };
        fs::create_dir_all(&target_dir)?;
        let temp_file_path = target_dir.join(format!(".{fname}.avif.tmp"));
        fs::write(&temp_file_path, &self.encoded_data)?;
        if let Err(e) = fs::rename(&temp_file_path, &target_path) {
            let _ = fs::remove_file(&temp_file_path);
            return Err(e.into());
        }

        if replace {
            // Remove the original, unless the AVIF was written over it.
            let canonical_target = target_path
                .canonicalize()
                .unwrap_or_else(|_| target_path.clone());
            if binding != canonical_target {
                fs::remove_file(&binding)?;
            }
        }

        Ok(target_path)
    }

    pub fn original_name(&self) -> String {
        self.metadata.filename.clone()
    }

    pub fn get_avif_bitmap(&self) -> Result<DynamicImage> {
        crate::decoder::decode_avif(&self.encoded_data)
    }
}
