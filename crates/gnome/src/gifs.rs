//! GIFs from Teams' own search, which asks GIPHY. As in Rusty Teams' `remote_image.rs`, a message
//! points at the GIF by its address; nothing is uploaded.

use teams_core::{Gif, ImageRef};

/// Higher ones go out smaller, as from the Teams web client.
const MAX_HEIGHT: u32 = 250;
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
    let (width, height) = capped(gif.width, gif.height);
    format!(
        "<p><img src=\"{}\" width=\"{width}\" height=\"{height}\" alt=\"{}\" \
         itemtype=\"http://schema.skype.com/Giphy\"></p>",
        teams_core::escape_html(&gif.url),
        teams_core::escape_html(&gif.title),
    )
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
    fn the_language_is_named_as_teams_does() {
        assert_eq!(language("it_IT.UTF-8"), "it-IT");
        assert_eq!(language("de"), "de");
        assert_eq!(language("C"), "en");
    }
}
