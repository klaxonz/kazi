//! In-memory screenshot import and previews. Only an explicit paste requests
//! clipboard contents. Rendering and re-opening a preview never read it again.

use std::io::{self, Cursor, Write};

use arboard::{Clipboard, ImageData};
use base64::{engine::general_purpose::STANDARD, Engine};
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{ExtendedColorType, ImageEncoder, ImageFormat, ImageReader, Limits};
use ratatui::style::Color;

use crate::{agent::attachments::MAX_IMAGE_BYTES, llm::ImagePart};

const MAX_SIDE: u32 = 32_768;
const MAX_DECODED: u64 = 128 * 1024 * 1024;
const TOO_LARGE: &str = "Image exceeds the 5 MiB attachment limit";
const TOO_MANY_PIXELS: &str = "Image dimensions too large for preview";

#[derive(Clone)]
pub(in crate::agent::tui) struct ImagePreview {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<Vec<Color>>,
}

impl std::fmt::Debug for ImagePreview {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImagePreview")
            .field("width", &self.width)
            .field("height", &self.height)
            .finish_non_exhaustive()
    }
}

pub(in crate::agent::tui) fn paste_image() -> Result<ImagePart, String> {
    let data = Clipboard::new()
        .and_then(|mut clipboard| clipboard.get_image())
        .map_err(clipboard_error)?;
    screenshot(data)
}

fn clipboard_error(error: arboard::Error) -> String {
    match error {
        arboard::Error::ContentNotAvailable => "No image on clipboard",
        arboard::Error::ClipboardOccupied => "Clipboard busy, try again",
        arboard::Error::ConversionFailure => "Cannot decode clipboard image",
        _ => "Image clipboard unavailable, use @path instead",
    }
    .into()
}

// Stop compression at the attachment limit, rather than buffering another
// full-size copy of a high-entropy screenshot only to discard it.
#[derive(Default)]
struct PngBytes {
    data: Vec<u8>,
    exceeded: bool,
}

impl Write for PngBytes {
    fn write(&mut self, chunk: &[u8]) -> io::Result<usize> {
        if chunk.len() > MAX_IMAGE_BYTES as usize - self.data.len() {
            self.exceeded = true;
            return Err(io::Error::other(TOO_LARGE));
        }
        self.data.extend_from_slice(chunk);
        Ok(chunk.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn screenshot(data: ImageData<'_>) -> Result<ImagePart, String> {
    let width = u32::try_from(data.width).map_err(|_| TOO_MANY_PIXELS)?;
    let height = u32::try_from(data.height).map_err(|_| TOO_MANY_PIXELS)?;
    if width == 0 || height == 0 {
        return Err("Empty clipboard image".into());
    }
    if width > MAX_SIDE
        || height > MAX_SIDE
        || u64::from(width) * u64::from(height) * 4 > MAX_DECODED
    {
        return Err(TOO_MANY_PIXELS.into());
    }
    // ImageEncoder expects an exact RGBA layout and panics on a bad length.
    if data.bytes.len() != data.width * data.height * 4 {
        return Err("Incomplete clipboard image".into());
    }
    let mut bytes = PngBytes::default();
    let result =
        PngEncoder::new_with_quality(&mut bytes, CompressionType::Default, FilterType::Adaptive)
            .write_image(&data.bytes, width, height, ExtendedColorType::Rgba8);
    // The PNG writer may emit its closing chunk in Drop.
    if bytes.exceeded {
        return Err(TOO_LARGE.into());
    }
    result.map_err(|_| "Cannot encode clipboard image")?;
    Ok(ImagePart::new("image/png", &bytes.data))
}

pub(in crate::agent::tui) fn preview_image(image: &ImagePart) -> Result<ImagePreview, String> {
    let format = match image.media_type.as_str() {
        "image/png" => ImageFormat::Png,
        "image/jpeg" => ImageFormat::Jpeg,
        "image/webp" => ImageFormat::WebP,
        "image/gif" => ImageFormat::Gif,
        _ => return Err("Unsupported image type".into()),
    };
    if image.data_base64.len() as u64 > MAX_IMAGE_BYTES.div_ceil(3) * 4 {
        return Err(TOO_LARGE.into());
    }
    let bytes = STANDARD
        .decode(&image.data_base64)
        .map_err(|_| "Invalid image data")?;
    if bytes.len() as u64 > MAX_IMAGE_BYTES {
        return Err(TOO_LARGE.into());
    }
    if image::guess_format(&bytes).ok() != Some(format) {
        return Err("Invalid image or file type mismatch".into());
    }
    // A small compressed input can declare an enormous pixel buffer.
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(MAX_DECODED);
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    reader.limits(limits);
    let decoded = reader.decode().map_err(|err| match err {
        image::ImageError::Limits(_) => TOO_MANY_PIXELS,
        _ => "Cannot decode image",
    })?;
    let width = decoded.width();
    let height = decoded.height();
    if width == 0 || height == 0 {
        return Err("Empty image".into());
    }
    let thumb = decoded.thumbnail(64, 24).to_rgba8();
    let pixels = thumb
        .rows()
        .enumerate()
        .map(|(y, row)| {
            row.enumerate()
                .map(|(x, pixel)| {
                    // Indicate transparency with a checkerboard in the preview only.
                    let background = if (x / 4 + y / 4) % 2 == 0 { 72 } else { 144 };
                    let [r, g, b, a] = pixel.0;
                    let alpha = u16::from(a);
                    let blend = |channel| {
                        ((u16::from(channel) * alpha + background * (255 - alpha) + 127) / 255)
                            as u8
                    };
                    Color::Rgb(blend(r), blend(g), blend(b))
                })
                .collect()
        })
        .collect();
    Ok(ImagePreview {
        width,
        height,
        pixels,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::borrow::Cow;

    fn sample(width: usize, height: usize, rgba: &[u8]) -> ImageData<'_> {
        ImageData {
            width,
            height,
            bytes: Cow::Borrowed(rgba),
        }
    }

    #[test]
    fn screenshots_remain_independent_and_preserve_pixels_and_aspect_ratio() {
        let red = [220, 40, 20, 255];
        let blue = [30, 40, 230, 255];
        let a = screenshot(sample(128, 32, &red.repeat(128 * 32))).unwrap();
        let b = screenshot(sample(32, 128, &blue.repeat(32 * 128))).unwrap();
        assert_eq!(a.media_type, "image/png");
        let before = b.clone();
        for (image, source, target, expected) in [
            (&a, (128, 32), (64, 16), Color::Rgb(220, 40, 20)),
            (&b, (32, 128), (6, 24), Color::Rgb(30, 40, 230)),
        ] {
            let view = preview_image(image).unwrap();
            assert_eq!((view.width, view.height), source);
            assert_eq!((view.pixels[0].len(), view.pixels.len()), target);
            assert!(view.pixels.iter().flatten().all(|pixel| *pixel == expected));
            assert!(!format!("{view:?}").contains("Rgb"));
        }
        assert_eq!(b, before);
    }

    #[test]
    fn preview_covers_supported_file_formats_without_reencoding_data() {
        let image = image::DynamicImage::new_rgb8(48, 24);
        for (format, media_type) in [
            (ImageFormat::Png, "image/png"),
            (ImageFormat::Jpeg, "image/jpeg"),
            (ImageFormat::Gif, "image/gif"),
            (ImageFormat::WebP, "image/webp"),
        ] {
            let mut out = Cursor::new(Vec::new());
            image.write_to(&mut out, format).unwrap();
            let original = out.into_inner();
            let data = ImagePart::new(media_type, &original);
            let view = preview_image(&data).unwrap();
            assert_eq!((view.width, view.height), (48, 24));
            assert_eq!(STANDARD.decode(data.data_base64).unwrap(), original);
        }
    }

    #[test]
    fn transparency_only_changes_thumbnail() {
        let rgba = [201, 18, 10, 0].repeat(24 * 24);
        let data = screenshot(sample(24, 24, &rgba)).unwrap();
        let view = preview_image(&data).unwrap();
        assert_eq!(view.pixels[0][0], Color::Rgb(72, 72, 72));
        assert_eq!(view.pixels[0][4], Color::Rgb(144, 144, 144));
        let bytes = STANDARD.decode(data.data_base64).unwrap();
        assert_eq!(
            image::load_from_memory(&bytes)
                .unwrap()
                .to_rgba8()
                .into_raw(),
            rgba
        );
    }

    #[test]
    fn malformed_images_and_oversize_payloads_are_rejected_without_logging_data() {
        let mut sink = PngBytes::default();
        sink.write_all(&vec![0; MAX_IMAGE_BYTES as usize]).unwrap();
        assert!(sink.write_all(&[1]).is_err());
        assert!(sink.exceeded);
        let mut good = screenshot(sample(1, 1, &[1, 2, 3, 255])).unwrap();
        good.media_type = "image/jpeg".into();
        assert!(preview_image(&good).unwrap_err().contains("mismatch"));
        for bad in [
            sample(0, 1, &[]),
            sample(2, 1, &[0; 4]),
            sample(usize::MAX, 1, &[]),
        ] {
            assert!(screenshot(bad).is_err());
        }
        let mut part = ImagePart::new("image/png", b"\x89PNG\r\n\x1a\nprivate");
        let error = preview_image(&part).unwrap_err();
        assert!(!error.contains("private"));
        part.data_base64 = "private bytes".into();
        assert_eq!(preview_image(&part).unwrap_err(), "Invalid image data");
        part.data_base64 = "A".repeat((MAX_IMAGE_BYTES.div_ceil(3) * 4 + 4) as usize);
        assert_eq!(preview_image(&part).unwrap_err(), TOO_LARGE);
        assert_eq!(
            clipboard_error(arboard::Error::ContentNotAvailable),
            "No image on clipboard"
        );
        assert!(!clipboard_error(arboard::Error::Unknown {
            description: "private".into()
        })
        .contains("private"));
    }
}
