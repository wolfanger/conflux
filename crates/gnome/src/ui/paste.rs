//! What Paste takes from the clipboard besides text: pictures (a screenshot, Copy Image in a
//! browser) and files copied in a file manager.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gtk::prelude::*;
use gtk::{gdk, gio, glib};

use crate::attachment::{Attachment, CHAT_PICTURE_MAX, Picture};

/// In this order: a program that offers several has the original first or a PNG of it.
const FORMATS: [&str; 4] = ["image/png", "image/jpeg", "image/gif", "image/webp"];
/// The program that owns the clipboard may not answer. For each thing asked of it.
const WAIT: Duration = Duration::from_secs(10);
const CHUNK: usize = 256 * 1024;

pub enum Pasted {
    Attachments(Vec<Attachment>),
    /// The text is what was copied.
    Text,
    Unreadable,
}

fn formats(clipboard: &gdk::Clipboard) -> gdk::ContentFormats {
    clipboard.formats().union_deserialize_types()
}

/// Whether there is more than text, so that it has to be read to know what to paste.
pub fn holds_more_than_text(clipboard: &gdk::Clipboard) -> bool {
    let formats = formats(clipboard);
    formats.contains_type(gdk::FileList::static_type())
        || formats.contains_type(gdk::Texture::static_type())
}

pub async fn read(clipboard: &gdk::Clipboard) -> Pasted {
    read_all(clipboard).await.unwrap_or(Pasted::Unreadable)
}

/// None when the clipboard does not answer.
async fn read_all(clipboard: &gdk::Clipboard) -> Option<Pasted> {
    let formats = formats(clipboard);
    if formats.contains_type(gdk::FileList::static_type()) {
        let list =
            clipboard.read_value_future(gdk::FileList::static_type(), glib::Priority::DEFAULT);
        let list = answer(list).await?;
        let files = list.ok().and_then(|list| list.get::<gdk::FileList>().ok());
        let paths: Vec<PathBuf> = files
            .map(|list| list.files().iter().filter_map(|file| file.path()).collect())
            .unwrap_or_default();
        let files = gio::spawn_blocking(move || from_files(paths)).await;
        let files = files.unwrap_or_default();
        if !files.is_empty() {
            return Some(Pasted::Attachments(files));
        }
    }
    if formats.contains_type(glib::GString::static_type()) {
        let text = answer(clipboard.read_text_future()).await?.ok().flatten();
        if text.is_some_and(|text| is_the_content(&text)) {
            return Some(Pasted::Text);
        }
    }
    if !formats.contains_type(gdk::Texture::static_type()) {
        return Some(Pasted::Text);
    }
    let picture = picture(clipboard).await?;
    let picture = Attachment::Picture(Arc::new(picture));
    Some(Pasted::Attachments(vec![picture]))
}

async fn answer<T>(question: impl Future<Output = T>) -> Option<T> {
    glib::future_with_timeout(WAIT, question).await.ok()
}

/// Office programs add a picture of the text or the cells copied: the text counts. Browsers add
/// its address to a copied picture: the picture counts.
fn is_the_content(text: &str) -> bool {
    let text = text.trim();
    let address = (text.starts_with("http://") || text.starts_with("https://"))
        && !text.contains(char::is_whitespace);
    !text.is_empty() && !address
}

/// A copied picture file goes into the message as a picture, any other as a file.
fn from_files(paths: Vec<PathBuf>) -> Vec<Attachment> {
    paths
        .into_iter()
        .filter(|path| path.is_file())
        .map(|path| match picture_file(&path) {
            Some(picture) => Attachment::Picture(Arc::new(picture)),
            None => Attachment::File(path),
        })
        .collect()
}

fn picture_file(path: &Path) -> Option<Picture> {
    let (kind, _) = gio::content_type_guess(Some(path), None);
    let mime = gio::content_type_get_mime_type(&kind)?;
    if !FORMATS.contains(&mime.as_str()) || std::fs::metadata(path).ok()?.len() > CHAT_PICTURE_MAX {
        return None;
    }
    let name = path.file_name()?.to_string_lossy().into_owned();
    Picture::read(std::fs::read(path).ok()?, Some(name))
}

/// The picture as it was copied, so a photo stays a JPEG; else what GTK makes of it.
async fn picture(clipboard: &gdk::Clipboard) -> Option<Picture> {
    if let Some(bytes) = answer(original(clipboard)).await? {
        let read = gio::spawn_blocking(move || Picture::read(bytes, None)).await;
        if let Ok(Some(picture)) = read {
            return Some(picture);
        }
    }
    let texture = answer(clipboard.read_texture_future()).await?;
    let texture = texture.ok().flatten()?;
    gio::spawn_blocking(move || Picture::from_texture(texture))
        .await
        .ok()
}

async fn original(clipboard: &gdk::Clipboard) -> Option<Vec<u8>> {
    let (stream, _) = clipboard
        .read_future(&FORMATS, glib::Priority::DEFAULT)
        .await
        .ok()?;
    let mut bytes = Vec::new();
    loop {
        let chunk = stream
            .read_bytes_future(CHUNK, glib::Priority::DEFAULT)
            .await
            .ok()?;
        if chunk.is_empty() {
            return Some(bytes);
        }
        bytes.extend_from_slice(&chunk);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copied_cells_are_text_and_a_picture_with_its_address_is_a_picture() {
        assert!(is_the_content("Mon\t12\nTue\t14"));
        assert!(is_the_content("see https://example.com/a.png"));
        assert!(!is_the_content("https://example.com/a.png\n"));
        assert!(!is_the_content("  "));
    }

    #[test]
    fn copied_files_keep_their_names_and_pictures_become_pictures() {
        let folder = tempfile::tempdir().expect("a folder");
        let (photo, notes) = (folder.path().join("plan.png"), folder.path().join("a.txt"));
        let broken = folder.path().join("broken.png");
        std::fs::write(&photo, crate::attachment::tests::png(8, 8)).expect("written");
        std::fs::write(&notes, "notes").expect("written");
        std::fs::write(&broken, "no picture").expect("written");
        let folder = folder.path().to_owned();
        let pasted = from_files(vec![photo, notes.clone(), broken.clone(), folder]);
        assert_eq!(pasted.len(), 3);
        assert!(matches!(&pasted[0], Attachment::Picture(picture) if picture.name == "plan.png"));
        assert_eq!(pasted[1], Attachment::File(notes));
        assert_eq!(pasted[2], Attachment::File(broken));
    }
}
