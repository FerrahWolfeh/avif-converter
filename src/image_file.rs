use crate::encoders::avif::encode::Encoder;
use crate::encoders::avif::format::constants::{ColorPrimaries, TransferCharacteristics};
use color_eyre::eyre::{bail, Result};
use image::{imageops::overlay, DynamicImage, ImageBuffer, ImageFormat, ImageReader};
use imgref::Img;
use log::debug;
use rgb::FromSlice;
use std::{
    borrow::Cow,
    fs,
    io::Cursor,
    path::{Path, PathBuf},
};

use crate::{exif::SourceMetadata, name_fun::Name, utils::write_atomic};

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
    pub icc_profile: Vec<u8>,
    /// What the pixels are in without a profile; `None` is sRGB.
    pub color: Option<(ColorPrimaries, TransferCharacteristics)>,
    pub format: ImageFormat,
    pub bitmap: DynamicImage,
    pub encoded_data: Vec<u8>,
    pub height: u32,
    pub width: u32,
}

/// Where the AVIF of `source` goes: `output` if it's a file, or `stem`.avif
/// in that directory, or beside the source.
pub fn output_path(source: &Path, output: Option<&Path>, stem: &str) -> std::io::Result<PathBuf> {
    let name = format!("{stem}.avif");
    Ok(match output {
        Some(dir) if dir.is_dir() => dir.join(name),
        Some(file) => file.to_path_buf(),
        None => source.canonicalize()?.with_file_name(name),
    })
}

/// Whether the pixels have more than 8 bits per channel.
fn is_deep(image: &DynamicImage) -> bool {
    let color = image.color();
    color.bytes_per_pixel() > color.channel_count()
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
            icc_profile: vec![],
            color: None,
            bitmap: DynamicImage::new_rgba8(0, 0),
            encoded_data: vec![],
            height: 0,
            width: 0,
            format: ImageFormat::Bmp,
        })
    }

    /// Decodes the file, upright, and reads the metadata to carry over.
    pub fn load_image_data(&mut self, remove_alpha: bool) -> Result<()> {
        let data = fs::read(&self.metadata.path)?;
        let format = ImageFormat::from_extension(&self.metadata.extension).unwrap();
        let (mut raw_image, metadata) = if format == ImageFormat::Avif {
            let image = crate::decoder::decode_avif(&data)?;
            (image, SourceMetadata::read_avif(&data))
        } else {
            let mut decoder =
                ImageReader::with_format(Cursor::new(&data), format).into_decoder()?;
            let metadata = SourceMetadata::read(&mut decoder, &data, format)?;
            (DynamicImage::from_decoder(decoder)?, metadata)
        };
        drop(data);
        raw_image.apply_orientation(metadata.orientation);
        self.exif_data = metadata.exif;
        self.xmp_data = metadata.xmp;
        self.icc_profile = metadata.icc;
        self.color = metadata.color;

        let (width, height) = (raw_image.width(), raw_image.height());

        if width < 32 {
            bail!("Image width too small for encode!");
        }

        if remove_alpha && raw_image.color().has_alpha() {
            debug!("Replacing transparent pixels with black");
            raw_image = if is_deep(&raw_image) {
                let black = image::Rgba([0, 0, 0, u16::MAX]);
                let mut square = ImageBuffer::from_pixel(width, height, black);
                overlay(&mut square, &raw_image.to_rgba16(), 0, 0);
                DynamicImage::ImageRgba16(square)
            } else {
                let black = image::Rgba([0, 0, 0, u8::MAX]);
                let mut square = ImageBuffer::from_pixel(width, height, black);
                overlay(&mut square, &raw_image, 0, 0);
                DynamicImage::ImageRgba8(square)
            };
        }

        self.bitmap = raw_image;
        self.format = format;
        self.width = width;
        self.height = height;

        Ok(())
    }

    pub fn is_loaded(&self) -> bool {
        !self.bitmap.as_bytes().is_empty()
    }

    /// Encodes the image with `encoder`, adding this file's Exif, XMP and
    /// ICC profile.
    pub fn convert_to_avif_stored(&mut self, encoder: Encoder, remove_alpha: bool) -> Result<u64> {
        if !self.is_loaded() {
            self.load_image_data(remove_alpha)?;
        }

        assert!(!self.bitmap.as_bytes().is_empty());

        let encoder = match self.color {
            Some((primaries, transfer)) => encoder.with_color(primaries, transfer),
            None => encoder,
        };
        let encoder = encoder
            .with_exif_data(self.exif_data.clone())
            .with_xmp_data(self.xmp_data.clone())
            .with_icc_profile(self.icc_profile.clone());
        let (w, h) = (self.width as usize, self.height as usize);

        let has_alpha = self.bitmap.color().has_alpha();
        self.encoded_data = if is_deep(&self.bitmap) {
            let rgba = has_alpha
                .then(|| self.bitmap.to_rgba16())
                .filter(|i| i.pixels().any(|p| p.0[3] != u16::MAX));
            if let Some(rgba) = rgba {
                debug!("{} has transparency, encoding alpha.", self.original_name());
                encoder.encode_rgba16(Img::new(rgba.as_rgba(), w, h))?
            } else {
                let rgb = self.bitmap.to_rgb16();
                encoder.encode_rgb16(Img::new(rgb.as_rgb(), w, h))?
            }
        } else {
            let rgba = has_alpha
                .then(|| match self.bitmap.as_rgba8() {
                    Some(img) => Cow::Borrowed(img),
                    None => Cow::Owned(self.bitmap.to_rgba8()),
                })
                .filter(|i| i.pixels().any(|p| p.0[3] != u8::MAX));
            if let Some(rgba) = rgba {
                debug!("{} has transparency, encoding alpha.", self.original_name());
                encoder.encode_rgba(Img::new(rgba.as_rgba(), w, h))?
            } else {
                let rgb = match self.bitmap.as_rgb8() {
                    Some(img) => Cow::Borrowed(img),
                    None => Cow::Owned(self.bitmap.to_rgb8()),
                };
                encoder.encode_rgb(Img::new(rgb.as_rgb(), w, h))?
            }
        }
        .avif_file;

        Ok(self.encoded_data.len() as u64)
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
        let target_path = output_path(&self.metadata.path, path.as_deref(), &fname)?;

        let same_bytes = || fs::read(&target_path).is_ok_and(|d| d == self.encoded_data);
        if target_path.exists() && !overwrite && !same_bytes() {
            bail!(
                "{} already exists (--overwrite writes over it)",
                target_path.display()
            );
        }

        write_atomic(&target_path, &self.encoded_data, |_| Ok(()))?;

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
