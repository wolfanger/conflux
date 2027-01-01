//! GIFs from Teams' own search, which asks GIPHY, and Teams' stickers. As in Rusty Teams'
//! `remote_image.rs`, a message points at one by its address; nothing is uploaded.

use teams_core::{Gif, ImageRef};

use crate::stickers::Sticker;

/// Higher ones go out smaller, as from the Teams web client.
const MAX_HEIGHT: u32 = 250;
const STICKER_SIZE: u32 = 250;
const DEMO_URL: &str = "https://media0.giphy.com/media/demo-";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GifError {
    /// Turned off by the organization.
    Disabled,
    Failed,
}

/// Height capped at `MAX_HEIGHT`, the shape kept.
fn capped(width: u32, height: u32) -> (u32, u32) {
    if height <= MAX_HEIGHT || height == 0 {
        return (width, height);
    }
    let scaled =
        (u64::from(width) * u64::from(MAX_HEIGHT) + u64::from(height) / 2) / u64::from(height);
    ((scaled as u32).max(1), MAX_HEIGHT)
}

/// The GIF as part of a message, in a paragraph of its own.
pub fn html(gif: &Gif) -> String {
    let size = capped(gif.width, gif.height);
    paragraph(&gif.url, size, &gif.title, "Giphy")
}

/// The same for a sticker.
pub fn sticker_html(sticker: &Sticker) -> String {
    let size = (STICKER_SIZE, STICKER_SIZE);
    paragraph(&sticker.url(), size, sticker.name, "Sticker")
}

fn paragraph(url: &str, (width, height): (u32, u32), title: &str, kind: &str) -> String {
    format!(
        "<p><img src=\"{}\" width=\"{width}\" height=\"{height}\" alt=\"{}\" \
         itemtype=\"http://schema.skype.com/{kind}\"></p>",
        teams_core::escape_html(url),
        teams_core::escape_html(title),
    )
}

/// A picture by its address alone, to load like one of a message.
pub fn still(url: String) -> ImageRef {
    ImageRef {
        id: url.clone(),
        url,
        width: None,
        height: None,
        alt: None,
    }
}

/// The small still picture of a sticker, with the text of one whose text can be changed.
pub fn sticker_preview(sticker: &Sticker) -> ImageRef {
    still(sticker.preview_url())
}

/// The small one for the search, to load like a picture of a message.
pub fn preview(gif: &Gif) -> ImageRef {
    ImageRef {
        id: gif.preview_url.clone(),
        url: gif.preview_url.clone(),
        width: Some(gif.preview_width),
        height: Some(gif.preview_height),
        alt: None,
    }
}

/// "it_IT.UTF-8" as Teams names it: "it-IT".
pub fn language(locale: &str) -> String {
    let name = locale.split(['.', '@']).next().unwrap_or_default();
    match name {
        "" | "C" | "POSIX" => "en".to_owned(),
        name => name.replace('_', "-"),
    }
}

/// The file of one of the demo's GIFs.
pub fn demo_path(url: &str) -> Option<std::path::PathBuf> {
    let drawn = url.starts_with(DEMO_URL);
    let path = drawn.then(|| crate::files::demo_picture_path(url))??;
    path.exists().then_some(path)
}

/// The demo's stickers: a smile in a color of their own, or a plain card for your text.
pub fn demo_sticker(url: &str) -> Option<std::path::PathBuf> {
    use image::{Rgba, RgbaImage};
    if !url.starts_with(&format!("https://{}/", chatsvc::teams_cdn::HOST)) {
        return None;
    }
    let path = crate::files::demo_picture_path(url)?;
    if path.exists() {
        return Some(path);
    }
    let card = url.to_lowercase().contains("template");
    let size = if card { 400 } else { 250 };
    let name = url.rsplit('/').next().unwrap_or_default();
    let name = name.split('.').next().unwrap_or_default();
    let hue = name.bytes().fold(7u32, |sum, byte| {
        sum.wrapping_mul(31).wrapping_add(u32::from(byte))
    });
    let shade = |shift: u32| 90 + ((hue >> shift) % 130) as u8;
    let color = Rgba([shade(0), shade(8), shade(16), 255]);
    let middle = f64::from(size) / 2.0;
    let picture = RgbaImage::from_fn(size, size, |x, y| {
        let (x, y) = (
            (f64::from(x) - middle) / middle,
            (f64::from(y) - middle) / middle,
        );
        let away = x.hypot(y);
        if card {
            return if x.abs().max(y.abs()) > 0.97 {
                color
            } else {
                Rgba([244, 236, 214, 255])
            };
        }
        let eye = (x.abs() - 0.32).hypot(y + 0.25) < 0.1;
        let mouth = (away - 0.55).abs() < 0.05 && y > 0.2;
        match away {
            away if away > 0.95 => Rgba([0, 0, 0, 0]),
            _ if eye || mouth => Rgba([30, 30, 30, 255]),
            _ => color,
        }
    });
    picture
        .save_with_format(&path, image::ImageFormat::Png)
        .ok()?;
    Some(path)
}

/// The demo's GIFs, drawn here: a ball that bounces in different colors.
pub fn demo(query: &str) -> Vec<Gif> {
    let wanted = query.trim().to_lowercase();
    let kinds = [
        ("Party", 240, 180, [233, 84, 32]),
        ("Thank you", 200, 200, [53, 132, 228]),
        ("Hello", 320, 180, [46, 194, 126]),
        ("Well done", 220, 300, [145, 65, 172]),
        ("Coffee break", 300, 200, [152, 106, 68]),
        ("Friday", 260, 160, [229, 165, 10]),
    ];
    let found = kinds
        .into_iter()
        .filter(|(title, ..)| title.to_lowercase().contains(&wanted));
    found
        .filter_map(|(title, width, height, color)| {
            let name = title.to_lowercase().replace(' ', "-");
            let url = format!("{DEMO_URL}{name}/giphy.gif");
            let path = crate::files::demo_picture_path(&url)?;
            if !path.exists() {
                std::fs::write(path, draw(width, height, color)?).ok()?;
            }
            Some(Gif {
                preview_url: url.clone(),
                url,
                title: title.to_owned(),
                width,
                height,
                preview_width: width,
                preview_height: height,
            })
        })
        .collect()
}

fn draw(width: u32, height: u32, [red, green, blue]: [u8; 3]) -> Option<Vec<u8>> {
    use image::{Delay, Frame, Rgba, RgbaImage, codecs::gif};
    const STEPS: u32 = 16;
    let radius = f64::from(height) / 6.0;
    let mut bytes = Vec::new();
    {
        let mut encoder = gif::GifEncoder::new(&mut bytes);
        encoder.set_repeat(gif::Repeat::Infinite).ok()?;
        for step in 0..STEPS {
            let turn = f64::from(step) / f64::from(STEPS);
            let x = radius + turn * (f64::from(width) - 2.0 * radius);
            let jump = (turn * 2.0 * std::f64::consts::PI).sin().abs();
            let y = f64::from(height) - radius - jump * (f64::from(height) - 2.0 * radius);
            let pixels = RgbaImage::from_fn(width, height, |column, row| {
                let away = (f64::from(column) - x).hypot(f64::from(row) - y);
                if away < radius {
                    Rgba([255, 255, 255, 255])
                } else {
                    Rgba([red, green, blue, 255])
                }
            });
            let delay = Delay::from_numer_denom_ms(60, 1);
            encoder
                .encode_frame(Frame::from_parts(pixels, 0, 0, delay))
                .ok()?;
        }
    }
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_gif_goes_out_as_teams_sends_it() {
        let gif = Gif {
            url: "https://media0.giphy.com/media/a/giphy.gif".into(),
            preview_url: "https://media0.giphy.com/media/a/200w.webp".into(),
            title: "Say \"hi\" & <wave>".into(),
            width: 480,
            height: 482,
            preview_width: 200,
            preview_height: 201,
        };
        // The tag of Rusty Teams' `remote_image.rs`.
        assert_eq!(
            html(&gif),
            "<p><img src=\"https://media0.giphy.com/media/a/giphy.gif\" width=\"249\" height=\"250\" \
             alt=\"Say &quot;hi&quot; &amp; &lt;wave&gt;\" itemtype=\"http://schema.skype.com/Giphy\"></p>"
        );
    }

    #[test]
    fn a_sticker_goes_out_as_teams_sends_it() {
        let sticker = crate::stickers::search("Clippy_HelloThere")[0];
        assert_eq!(
            sticker_html(sticker),
            "<p><img src=\"https://statics.teams.cdn.office.net/evergreen-assets/stickerassets/\
             clippy-250x250/Clippy_HelloThere.gif?v=5\" width=\"250\" height=\"250\" \
             alt=\"Hello There\" itemtype=\"http://schema.skype.com/Sticker\"></p>"
        );
    }

    #[test]
    fn the_language_is_named_as_teams_does() {
        assert_eq!(language("it_IT.UTF-8"), "it-IT");
        assert_eq!(language("de"), "de");
        assert_eq!(language("C"), "en");
    }
}
