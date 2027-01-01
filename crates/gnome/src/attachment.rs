//! What goes out with a message: files, which Teams keeps in OneDrive or SharePoint, GIFs and
//! stickers, which it points at, and pasted pictures, which are part of the message. A picture stays in memory, nothing is saved.
//!
//! The limits and the shrinking are those of Rusty Teams' `attachment_tray.rs`, which follows
//! the Teams web client.

use std::io::Cursor;
use std::path::PathBuf;
use std::sync::Arc;

use gtk::prelude::*;
use gtk::{gdk, glib};
use teams_core::HostedImage;

/// A larger picture goes as a file.
pub const CHAT_PICTURE_MAX: u64 = 20 * 1024 * 1024;
/// What a larger picture in a chat is shrunk to.
const SHRUNK_SIZE: u64 = 12 * 1024 * 1024;
const LONGEST_SIDE: i32 = 10_000;
const JPEG_GENTLE_BELOW: f64 = 0.7;
const JPEG_KEPT_SHARE: f64 = 0.9;
/// A browser's quality for a redrawn JPEG.
const JPEG_QUALITY: u8 = 92;
/// A larger picture stays as it is rather than being decoded into gigabytes.
const DECODED_MAX: u64 = 1 << 30;
/// A channel message carries all its pictures in one request of about 4 MB.
const CHANNEL_PICTURE_MAX: u64 = 1024 * 1024;
const CHANNEL_TOTAL_MAX: u64 = 5 * 512 * 1024;

#[derive(Debug, Clone)]
pub enum Attachment {
    File(PathBuf),
    Picture(Arc<Picture>),
    Gif(Arc<teams_core::Gif>),
    Sticker(&'static crate::stickers::Sticker),
}

impl From<PathBuf> for Attachment {
    fn from(path: PathBuf) -> Self {
        Self::File(path)
    }
}

impl PartialEq for Attachment {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::File(one), Self::File(other)) => one == other,
            (Self::Picture(one), Self::Picture(other)) => Arc::ptr_eq(one, other),
            (Self::Gif(one), Self::Gif(other)) => one == other,
            (Self::Sticker(one), Self::Sticker(other)) => one == other,
            _ => false,
        }
    }
}

impl Attachment {
    pub fn name(&self) -> String {
        match self {
            Self::File(path) => path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| "file".to_owned()),
            Self::Picture(picture) => picture.name.clone(),
            Self::Sticker(sticker) => sticker.name.to_owned(),
            Self::Gif(gif) => match gif.title.trim() {
                "" => "GIF".to_owned(),
                title => title.to_owned(),
            },
        }
    }

    pub fn size(&self) -> Option<u64> {
        match self {
            Self::File(path) => std::fs::metadata(path).map(|meta| meta.len()).ok(),
            Self::Picture(picture) => Some(picture.bytes.len() as u64),
            Self::Gif(_) | Self::Sticker(_) => None,
        }
    }
}

/// The formats Teams takes inside a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Format {
    Png,
    Jpeg,
    Gif,
    Webp,
}

impl Format {
    fn of(bytes: &[u8]) -> Option<Self> {
        match bytes {
            [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n', ..] => Some(Self::Png),
            [0xff, 0xd8, 0xff, ..] => Some(Self::Jpeg),
            [b'G', b'I', b'F', b'8', b'7' | b'9', b'a', ..] => Some(Self::Gif),
            [
                b'R',
                b'I',
                b'F',
                b'F',
                _,
                _,
                _,
                _,
                b'W',
                b'E',
                b'B',
                b'P',
                ..,
            ] => Some(Self::Webp),
            _ => None,
        }
    }

    fn mime(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Gif => "image/gif",
            Self::Webp => "image/webp",
        }
    }

    fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Gif => "gif",
            Self::Webp => "webp",
        }
    }
}

pub struct Picture {
    pub name: String,
    pub texture: gdk::Texture,
    pub bytes: Arc<Vec<u8>>,
    format: Format,
}

impl std::fmt::Debug for Picture {
    /// Neither the name nor the picture belongs in a log.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "Picture({} bytes)", self.bytes.len())
    }
}

impl Picture {
    /// None for what is no picture Teams takes. Decodes it: not for the main thread.
    pub fn read(bytes: Vec<u8>, name: Option<String>) -> Option<Self> {
        let format = Format::of(&bytes)?;
        let bytes = Arc::new(bytes);
        let texture = gdk::Texture::from_bytes(&glib::Bytes::from(bytes.as_slice())).ok()?;
        Some(Self {
            name: name.unwrap_or_else(|| format!("pasted-image.{}", format.extension())),
            texture,
            bytes,
            format,
        })
    }

    /// From a picture in a format Teams does not take. Not for the main thread either.
    pub fn from_texture(texture: gdk::Texture) -> Self {
        Self {
            name: format!("pasted-image.{}", Format::Png.extension()),
            bytes: Arc::new(texture.save_to_png_bytes().to_vec()),
            texture,
            format: Format::Png,
        }
    }

    /// The picture as part of a message; none when it is too large for that and goes as a file.
    /// `used`: how much the message's pictures take so far. Not for the main thread.
    pub fn inline(&self, channel: bool, used: &mut u64) -> Option<HostedImage> {
        let shrunk = if channel { None } else { self.shrunk() };
        let bytes = match shrunk {
            Some(bytes) => Arc::new(bytes),
            None => self.bytes.clone(),
        };
        let size = bytes.len() as u64;
        if !fits(channel, size, *used) {
            return None;
        }
        *used += size;
        Some(HostedImage {
            content_type: self.format.mime().to_owned(),
            bytes,
        })
    }

    /// None when it stays as it is. Like Teams on the web, except that a GIF is never redrawn: it
    /// would stand still.
    fn shrunk(&self) -> Option<Vec<u8>> {
        use image::ImageDecoder as _;

        let format = match self.format {
            Format::Png => image::ImageFormat::Png,
            Format::Jpeg => image::ImageFormat::Jpeg,
            Format::Webp => image::ImageFormat::WebP,
            Format::Gif => return None,
        };
        let size = self.bytes.len() as u64;
        let longest = self.texture.width().max(self.texture.height());
        let scale = scale(longest, size, self.format);
        if scale >= 1.0 {
            return None;
        }
        let mut decoder = image::ImageReader::with_format(Cursor::new(&**self.bytes), format)
            .into_decoder()
            .ok()?;
        if decoder.total_bytes() > DECODED_MAX {
            return None;
        }
        let orientation = decoder.orientation().ok()?;
        let mut picture = image::DynamicImage::from_decoder(decoder).ok()?;
        picture.apply_orientation(orientation);
        let side = |length: u32| ((f64::from(length) * scale) as u32).max(1);
        let (width, height) = (side(picture.width()), side(picture.height()));
        let filter = image::imageops::FilterType::Triangle;
        let picture = if picture.color().has_alpha() {
            // Else the colour hidden in transparent pixels shows at their edges.
            let mut pixels = picture.into_rgba8();
            pixels.pixels_mut().for_each(premultiply);
            let mut pixels = image::imageops::resize(&pixels, width, height, filter);
            pixels.pixels_mut().for_each(unpremultiply);
            image::DynamicImage::ImageRgba8(pixels)
        } else {
            picture.resize_exact(width, height, filter)
        };
        let mut out = Vec::new();
        let written = match self.format {
            Format::Jpeg => picture.to_rgb8().write_with_encoder(
                image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, JPEG_QUALITY),
            ),
            _ => picture.write_to(&mut Cursor::new(&mut out), format),
        };
        written.ok()?;
        // Redrawn it can be larger than it was.
        (out.len() as u64 <= CHAT_PICTURE_MAX).then_some(out)
    }
}

fn premultiply(pixel: &mut image::Rgba<u8>) {
    let alpha = u32::from(pixel[3]);
    for channel in &mut pixel.0[..3] {
        *channel = ((u32::from(*channel) * alpha + 127) / 255) as u8;
    }
}

fn unpremultiply(pixel: &mut image::Rgba<u8>) {
    let alpha = u32::from(pixel[3]);
    for channel in &mut pixel.0[..3] {
        *channel = match alpha {
            0 => 0,
            _ => ((u32::from(*channel) * 255 + alpha / 2) / alpha).min(255) as u8,
        };
    }
}

fn fits(channel: bool, size: u64, used: u64) -> bool {
    if channel {
        size <= CHANNEL_PICTURE_MAX && used + size <= CHANNEL_TOTAL_MAX
    } else {
        size <= CHAT_PICTURE_MAX
    }
}

fn scale(longest: i32, size: u64, format: Format) -> f64 {
    let by_size = if size <= CHAT_PICTURE_MAX {
        1.0
    } else if format == Format::Jpeg {
        let ratio = CHAT_PICTURE_MAX as f64 / size as f64;
        if ratio < JPEG_GENTLE_BELOW {
            ratio + (1.0 - ratio) * JPEG_KEPT_SHARE
        } else {
            ratio
        }
    } else {
        (SHRUNK_SIZE as f64 / size as f64).sqrt()
    };
    by_size.min(f64::from(LONGEST_SIDE) / f64::from(longest.max(1)))
}

/// The text of a message with its pictures below it, where the chat service and Graph find them
/// by number.
pub fn with_pictures(html: &str, count: usize) -> String {
    let pictures = (1..=count).map(|index| {
        format!("<p><img alt=\"image\" src=\"../hostedContents/{index}/$value\"></p>")
    });
    std::iter::once(html.to_owned()).chain(pictures).collect()
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn png(width: u32, height: u32) -> Vec<u8> {
        let mut png = Vec::new();
        image::RgbaImage::from_pixel(width, height, image::Rgba([200, 30, 30, 255]))
            .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
            .expect("a PNG");
        png
    }

    #[test]
    fn a_pasted_picture_goes_out_unchanged() {
        let bytes = png(40, 20);
        let picture = Picture::read(bytes.clone(), None).expect("a picture");
        assert_eq!(picture.name, "pasted-image.png");
        let mut used = 0;
        let image = picture.inline(false, &mut used).expect("fits");
        assert_eq!(image.content_type, "image/png");
        assert_eq!(*image.bytes, bytes);
        assert_eq!(used, bytes.len() as u64);
    }

    #[test]
    fn what_is_no_picture_is_refused() {
        assert!(Picture::read(b"<svg/>".to_vec(), None).is_none());
        assert!(Picture::read(b"\x89PNG\r\n\x1a\nbroken".to_vec(), None).is_none());
    }

    #[test]
    fn a_picture_longer_than_teams_allows_shrinks_in_a_chat_only() {
        let bytes = png(4, 12_000);
        let picture = Picture::read(bytes.clone(), None).expect("a picture");
        let sent = picture.inline(false, &mut 0).expect("fits");
        let sent = Picture::read(sent.bytes.to_vec(), None).expect("a picture");
        assert_eq!((sent.texture.width(), sent.texture.height()), (3, 10_000));
        let sent = picture.inline(true, &mut 0).expect("fits");
        assert_eq!(*sent.bytes, bytes);
    }

    #[test]
    fn a_long_photo_stays_a_photo() {
        let mut photo = Vec::new();
        image::RgbImage::from_pixel(12_000, 30, image::Rgb([90, 120, 60]))
            .write_to(&mut Cursor::new(&mut photo), image::ImageFormat::Jpeg)
            .expect("a JPEG");
        let picture = Picture::read(photo, None).expect("a picture");
        assert_eq!(picture.name, "pasted-image.jpg");
        let sent = picture.inline(false, &mut 0).expect("fits");
        assert_eq!(sent.content_type, "image/jpeg");
        let sent = Picture::read(sent.bytes.to_vec(), None).expect("a picture");
        assert_eq!((sent.format, sent.texture.width()), (Format::Jpeg, 10_000));
    }

    #[test]
    fn a_channel_message_takes_less_than_a_chat_message() {
        assert!(fits(false, CHAT_PICTURE_MAX, CHAT_PICTURE_MAX));
        assert!(!fits(false, CHAT_PICTURE_MAX + 1, 0));
        assert!(fits(true, CHANNEL_PICTURE_MAX, CHANNEL_PICTURE_MAX));
        assert!(!fits(true, CHANNEL_PICTURE_MAX + 1, 0));
        assert!(!fits(true, CHANNEL_PICTURE_MAX, 2 * CHANNEL_PICTURE_MAX));
    }

    #[test]
    fn a_large_picture_is_scaled_by_its_size() {
        let near = |one: f64, other: f64| (one - other).abs() < 0.001;
        assert!(scale(100, CHAT_PICTURE_MAX, Format::Png) >= 1.0);
        assert!(near(scale(100, 4 * SHRUNK_SIZE, Format::Png), 0.5));
        assert!(near(scale(100, 2 * CHAT_PICTURE_MAX, Format::Jpeg), 0.95));
        assert!(near(scale(20_000, 1, Format::Jpeg), 0.5));
    }

    #[test]
    fn pictures_stand_below_the_text_in_their_order() {
        assert_eq!(
            with_pictures("<p>Look</p>", 2),
            "<p>Look</p><p><img alt=\"image\" src=\"../hostedContents/1/$value\"></p>\
             <p><img alt=\"image\" src=\"../hostedContents/2/$value\"></p>"
        );
        assert_eq!(with_pictures("<p>Look</p>", 0), "<p>Look</p>");
    }
}
