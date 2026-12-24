//! Decoding of overlay images and their image XObjects.

use std::{
    fs,
    io::{Cursor, Read},
    path::Path,
};

use image::{DynamicImage, GenericImageView, ImageDecoder, ImageFormat, metadata::Orientation};
use lopdf::{Dictionary, Document, Object, ObjectId, Stream, dictionary};

use crate::error::{Error, Result};

const MAX_IMAGE_DIMENSION: u32 = 16_384;
const MAX_IMAGE_ALLOC_BYTES: u64 = 128 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ColorSpace {
    Rgb,
    Gray,
}

impl ColorSpace {
    fn name(self) -> &'static str {
        match self {
            Self::Rgb => "DeviceRGB",
            Self::Gray => "DeviceGray",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Samples {
    Raw(Vec<u8>),
    Jpeg(Vec<u8>),
}

/// The image XObject of an overlay image, as stored in the PDF.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Picture {
    width: u32,
    height: u32,
    color_space: ColorSpace,
    samples: Samples,
    alpha: Option<Vec<u8>>,
}

fn limits() -> image::Limits {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_DIMENSION);
    limits.max_image_height = Some(MAX_IMAGE_DIMENSION);
    limits.max_alloc = Some(MAX_IMAGE_ALLOC_BYTES);
    limits
}

impl Picture {
    /// Loads a picture as RGB samples and ignores its orientation metadata.
    pub(crate) fn load_rgb(path: &Path) -> Result<Self> {
        let describe =
            |error: &dyn std::fmt::Display| Error::target(format!("{}: {error}", path.display()));
        let mut reader = image::ImageReader::open(path)
            .and_then(image::ImageReader::with_guessed_format)
            .map_err(|error| describe(&error))?;
        reader.limits(limits());
        let image = reader.decode().map_err(|error| describe(&error))?;
        Ok(Self::from_image(image, ColorSpace::Rgb))
    }

    /// Loads a picture in its own color space, keeping JPEG data that PDF readers can decode.
    pub(crate) fn load(path: &Path) -> Result<(Self, Orientation)> {
        let describe =
            |error: &dyn std::fmt::Display| Error::target(format!("{}: {error}", path.display()));
        let mut bytes = Vec::new();
        fs::File::open(path)
            .and_then(|file| file.take(MAX_IMAGE_ALLOC_BYTES + 1).read_to_end(&mut bytes))
            .map_err(|error| describe(&error))?;
        if bytes.len() as u64 > MAX_IMAGE_ALLOC_BYTES {
            return Err(describe(&format_args!(
                "image file exceeds maximum size of {MAX_IMAGE_ALLOC_BYTES} bytes"
            )));
        }
        let mut reader = image::ImageReader::new(Cursor::new(&bytes))
            .with_guessed_format()
            .map_err(|error| describe(&error))?;
        reader.limits(limits());
        let is_jpeg = reader.format() == Some(ImageFormat::Jpeg);
        let mut decoder = reader.into_decoder().map_err(|error| describe(&error))?;
        limits()
            .reserve(decoder.total_bytes())
            .map_err(|error| describe(&error))?;
        let orientation = decoder.orientation().map_err(|error| describe(&error))?;
        // JPEG data is decoded even when it is embedded as is, so that broken files are rejected.
        let image = DynamicImage::from_decoder(decoder).map_err(|error| describe(&error))?;
        let color_space = if image.color().has_color() {
            ColorSpace::Rgb
        } else {
            ColorSpace::Gray
        };
        let jpeg = is_jpeg
            .then(|| embeddable_jpeg(&bytes, color_space))
            .flatten();
        let picture = match jpeg {
            Some(jpeg) => Self {
                width: image.width(),
                height: image.height(),
                color_space,
                samples: Samples::Jpeg(jpeg),
                alpha: None,
            },
            None => Self::from_image(image, color_space),
        };
        Ok((picture, orientation))
    }

    fn from_image(image: DynamicImage, color_space: ColorSpace) -> Self {
        let (width, height) = image.dimensions();
        let alpha = image
            .color()
            .has_alpha()
            .then(|| {
                image
                    .to_rgba8()
                    .pixels()
                    .map(|pixel| pixel.0[3])
                    .collect::<Vec<_>>()
            })
            .filter(|alpha| alpha.iter().any(|&value| value != 255));
        let samples = match color_space {
            ColorSpace::Rgb => image.into_rgb8().into_raw(),
            ColorSpace::Gray => image.into_luma8().into_raw(),
        };
        Self {
            width,
            height,
            color_space,
            samples: Samples::Raw(samples),
            alpha,
        }
    }

    fn dictionary(&self, color_space: ColorSpace) -> Dictionary {
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => self.width as i64,
            "Height" => self.height as i64,
            "ColorSpace" => color_space.name(),
            "BitsPerComponent" => 8,
        }
    }

    pub(crate) fn install(&self, document: &mut Document) -> Result<ObjectId> {
        let smask = match &self.alpha {
            Some(alpha) => {
                let mut stream = Stream::new(self.dictionary(ColorSpace::Gray), alpha.clone());
                stream.compress().map_err(Error::target)?;
                Some(document.add_object(stream))
            }
            None => None,
        };
        let content = match &self.samples {
            Samples::Raw(content) | Samples::Jpeg(content) => content.clone(),
        };
        let mut dictionary = self.dictionary(self.color_space);
        if let Some(smask) = smask {
            dictionary.set("SMask", Object::Reference(smask));
        }
        let mut stream = Stream::new(dictionary, content);
        match self.samples {
            Samples::Raw(_) => stream.compress().map_err(Error::target)?,
            Samples::Jpeg(_) => stream.dict.set("Filter", "DCTDecode"),
        }
        Ok(document.add_object(stream))
    }
}

/// Returns the JPEG without metadata segments when every PDF reader decodes it to the same
/// samples: 8-bit gray or YCbCr/RGB data in a baseline, extended, or progressive frame.
fn embeddable_jpeg(bytes: &[u8], color_space: ColorSpace) -> Option<Vec<u8>> {
    let mut output = bytes
        .get(..2)
        .filter(|start| *start == b"\xff\xd8")?
        .to_vec();
    let mut position = 2;
    let mut frame_components: Option<Vec<u8>> = None;
    let mut adobe_transform = None;
    loop {
        if *bytes.get(position)? != 0xff {
            return None;
        }
        while *bytes.get(position)? == 0xff {
            position += 1;
        }
        let marker = bytes[position];
        position += 1;
        if marker == 0xd9 {
            output.extend_from_slice(&[0xff, 0xd9]);
            break;
        }
        let length = usize::from(u16::from_be_bytes([
            *bytes.get(position)?,
            *bytes.get(position + 1)?,
        ]));
        let segment = bytes.get(position..position + length)?;
        let payload = segment.get(2..)?;
        position += length;
        let keep = match marker {
            0xc0..=0xc2 => {
                if payload.first() != Some(&8) || frame_components.is_some() {
                    return None;
                }
                let components = payload
                    .get(6..)?
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .map(|chunk| chunk[0]);
                frame_components = Some(components.collect());
                true
            }
            // DHT, DQT, DRI and SOS
            0xc4 | 0xda | 0xdb | 0xdd => true,
            0xe0 => payload.starts_with(b"JFIF\0"),
            0xee if payload.starts_with(b"Adobe") => {
                adobe_transform = Some(*payload.get(11)?);
                true
            }
            0xe1..=0xef | 0xfe => false,
            _ => return None,
        };
        if keep {
            output.extend_from_slice(&[0xff, marker]);
            output.extend_from_slice(segment);
        }
        if marker == 0xda {
            let start = position;
            while !(*bytes.get(position)? == 0xff
                && !matches!(*bytes.get(position + 1)?, 0x00 | 0xd0..=0xd7 | 0xff))
            {
                position += 1;
            }
            output.extend_from_slice(&bytes[start..position]);
        }
    }
    let components = frame_components?;
    let supported = match color_space {
        ColorSpace::Gray => components.len() == 1,
        // Without an Adobe segment, readers disagree about components named `RGB`.
        ColorSpace::Rgb => {
            components.len() == 3
                && match adobe_transform {
                    Some(transform) => transform <= 1,
                    None => components != b"RGB",
                }
        }
    };
    supported.then_some(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jpeg(image: DynamicImage) -> Vec<u8> {
        let mut bytes = Cursor::new(Vec::new());
        image.write_to(&mut bytes, ImageFormat::Jpeg).unwrap();
        bytes.into_inner()
    }

    fn gradient() -> DynamicImage {
        DynamicImage::ImageRgb8(image::RgbImage::from_fn(33, 17, |x, y| {
            image::Rgb([(x * 7) as u8, (y * 13) as u8, (x * y) as u8])
        }))
    }

    #[test]
    fn embeddable_jpeg_drops_metadata_and_trailing_data_but_keeps_samples() {
        let original = jpeg(gradient());
        let mut noisy = original[..2].to_vec();
        noisy.extend_from_slice(b"\xff\xe1\x00\x0aGPSDATA!");
        noisy.extend_from_slice(b"\xff\xfe\x00\x08SECRET");
        noisy.extend_from_slice(&original[2..]);
        noisy.extend_from_slice(b"TRAILER");
        let embedded = embeddable_jpeg(&noisy, ColorSpace::Rgb).unwrap();
        assert_eq!(embedded, original);
    }

    #[test]
    fn embeddable_jpeg_rejects_ambiguous_or_unsupported_frames() {
        let original = jpeg(gradient());
        assert!(embeddable_jpeg(&original, ColorSpace::Gray).is_none());
        assert!(embeddable_jpeg(&original[..original.len() - 2], ColorSpace::Rgb).is_none());
        let frame = original
            .windows(2)
            .position(|window| window == b"\xff\xc0")
            .unwrap();
        let mut twelve_bit = original.clone();
        twelve_bit[frame + 4] = 12;
        assert!(embeddable_jpeg(&twelve_bit, ColorSpace::Rgb).is_none());
        let mut lossless = original.clone();
        lossless[frame + 1] = 0xc3;
        assert!(embeddable_jpeg(&lossless, ColorSpace::Rgb).is_none());
        let mut named_rgb = original;
        for (index, name) in b"RGB".iter().enumerate() {
            named_rgb[frame + 10 + index * 3] = *name;
        }
        assert!(embeddable_jpeg(&named_rgb, ColorSpace::Rgb).is_none());
    }
}
