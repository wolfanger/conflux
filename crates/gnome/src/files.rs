//! Files and links shared in conversations, after Rusty Teams (`crates/app-base/src/downloads.rs`,
//! `channel_files.rs`, `format.rs`): where a download goes and under what name, size labels, the
//! list of what a chat shared, newest first in "This week" and "Earlier", and how a channel's
//! library lists its folders and files.

use crate::format::{Clock, decimal, list_time};
use crate::i18n::{gettext, tr, trn};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use chrono::{DateTime, Local, NaiveDate, Utc};
use percent_encoding::percent_decode_str;
use store::MessageRecord;
use teams_core::{DriveEntry, DriveItemVersion, FileCard, FileKind, LibraryFile};

const FALLBACK_FILE_NAME: &str = "download";
const MAX_EXTENSION_BYTES: usize = 10;
const WEEK_DAYS: i64 = 6;
const EXCERPT_WORDS: usize = 6;
/// A listing's download link is used this long, as Rusty Teams does (it expires after an hour).
const DOWNLOAD_URL_LIFETIME: Duration = Duration::from_secs(50 * 60);

/// A name that is safe on every file system: no path separators, control or reserved characters.
pub fn safe_file_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|character| {
            if character.is_control() || "/\\:*?\"<>|".contains(character) {
                '_'
            } else {
                character
            }
        })
        .collect();
    let trimmed = cleaned.trim_start().trim_end_matches([' ', '.']);
    if trimmed.is_empty() {
        FALLBACK_FILE_NAME.to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn split_extension(file_name: &str) -> (&str, &str) {
    match file_name.rfind('.') {
        Some(dot) if dot > 0 && file_name.len() - dot <= MAX_EXTENSION_BYTES => {
            file_name.split_at(dot)
        }
        _ => (file_name, ""),
    }
}

/// `report.pdf`, then `report (1).pdf`, `report (2).pdf`, ...
pub fn numbered_name(file_name: &str, number: usize) -> String {
    let (stem, extension) = split_extension(file_name);
    if number == 0 {
        format!("{stem}{extension}")
    } else {
        format!("{stem} ({number}){extension}")
    }
}

/// The first name in `directory` that is not taken.
pub fn free_name(directory: &Path, file_name: &str) -> String {
    let file_name = safe_file_name(file_name);
    (0usize..)
        .map(|number| numbered_name(&file_name, number))
        .find(|name| !directory.join(name).exists())
        .expect("the numbering never runs out")
}

/// The Downloads folder, else home.
pub fn downloads_directory() -> PathBuf {
    gtk::glib::user_special_dir(gtk::glib::UserDirectory::Downloads)
        .or_else(|| Some(gtk::glib::home_dir().join("Downloads")).filter(|dir| dir.is_dir()))
        .unwrap_or_else(gtk::glib::home_dir)
}

/// `900 B`, `47 KB`, `5.3 MB`, as Teams shows file sizes.
pub fn size_label(bytes: u64) -> String {
    const KIB: f64 = 1024.;
    let value = bytes as f64;
    if value < KIB {
        tr!("{size} B", size = bytes)
    } else if value < KIB * KIB {
        tr!("{size} KB", size = format!("{:.0}", value / KIB))
    } else {
        let megabytes = format!("{:.1}", value / (KIB * KIB));
        tr!(
            "{size} MB",
            size = decimal(megabytes.trim_end_matches(".0"))
        )
    }
}

/// The symbolic icon for a kind of file.
pub fn icon_name(kind: FileKind) -> &'static str {
    match kind {
        FileKind::Word | FileKind::Pdf => "x-office-document-symbolic",
        FileKind::Excel => "x-office-spreadsheet-symbolic",
        FileKind::PowerPoint => "x-office-presentation-symbolic",
        FileKind::Image => "image-x-generic-symbolic",
        FileKind::Video => "video-x-generic-symbolic",
        FileKind::Archive => "package-x-generic-symbolic",
        FileKind::Loop => "view-paged-symbolic",
        FileKind::Other => "text-x-generic-symbolic",
    }
}

/// What the card says under the name, as Rusty Teams' file cards: "PDF document · 2 MB".
pub fn description(card: &FileCard) -> String {
    let kind = match card.kind {
        FileKind::Word => gettext("Word document"),
        FileKind::Excel => gettext("Excel spreadsheet"),
        FileKind::PowerPoint => gettext("PowerPoint"),
        FileKind::Pdf => gettext("PDF document"),
        FileKind::Image => gettext("Image"),
        FileKind::Video => gettext("Video"),
        FileKind::Archive => gettext("Archive"),
        FileKind::Loop => gettext("Loop component"),
        FileKind::Other => gettext("File"),
    };
    match card.size {
        Some(size) => format!("{kind} \u{b7} {}", size_label(size)),
        None => kind,
    }
}

/// Loop components live in the browser only; everything else can be downloaded.
/// Picture files the image viewer opens: raster kinds only. Not SVG, which can carry scripts and
/// may open in a browser, nor TIFF.
const VIEWER_EXTENSIONS: [&str; 8] = ["png", "jpg", "jpeg", "gif", "webp", "bmp", "heic", "avif"];

/// Whether a click opens the file in the image viewer (Rusty Teams #972). Core's
/// [`FileKind::Image`] also takes SVG and any name sent with an `image/*` content type, such as
/// `notes.html` as `image/png`; the viewer takes only names with a raster picture extension, so
/// the file it saves keeps one.
pub fn opens_in_viewer(card: &FileCard) -> bool {
    card.kind == FileKind::Image
        && Path::new(&card.name)
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| {
                VIEWER_EXTENSIONS.contains(&extension.to_ascii_lowercase().as_str())
            })
}

/// Whether a click plays the file in Conflux's own player. By its name: what was fetched is
/// looked at again with [`is_video`].
pub fn plays_here(card: &FileCard) -> bool {
    FileKind::from_name(&card.name) == FileKind::Video
}

/// What the file at `path` is by its first bytes, whatever its name says.
fn mime_of(path: &Path) -> Option<String> {
    use std::io::Read;
    let mut head = Vec::new();
    let read = std::fs::File::open(path).and_then(|file| file.take(4096).read_to_end(&mut head));
    if read.is_err() || head.is_empty() {
        return None;
    }
    // Without the name: with one, GIO trusts the extension and ignores the bytes.
    let (content_type, _) = gtk::gio::content_type_guess(None::<&Path>, head.as_slice());
    Some(
        gtk::gio::content_type_get_mime_type(&content_type)
            .map_or_else(|| content_type.to_string(), |mime| mime.to_string()),
    )
}

/// Whether the fetched file at `path` is a raster picture: an `image/*` type that is not SVG.
pub fn is_raster_picture(path: &Path) -> bool {
    mime_of(path).is_some_and(|mime| mime.starts_with("image/") && !mime.contains("svg"))
}

/// Whether the file at `path` is a video itself, by its bytes. A playlist is not, nor is a
/// QuickTime movie that only names another address: the player would load what they name.
pub fn is_video(path: &Path) -> bool {
    use std::io::Read;
    let mut head = [0; 8];
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    if file.read_exact(&mut head).is_err() {
        return false;
    }
    // GIO knows only some kinds of MP4 and QuickTime, which all start with one of these.
    let atoms: [&[u8]; 7] = [
        b"ftyp", b"moov", b"mdat", b"wide", b"free", b"skip", b"pnot",
    ];
    if atoms.contains(&&head[4..]) {
        return !names_another_movie(&mut file).unwrap_or(true);
    }
    mime_of(path).is_some_and(|mime| {
        mime == "application/x-matroska"
            || (mime.starts_with("video/")
                && !mime.contains("mpegurl")
                && !mime.contains("mp4")
                && !mime.contains("quicktime"))
    })
}

/// Whether an MP4 or QuickTime file's index names another movie (`rmra`), or is packed (`cmov`),
/// so that this cannot be told.
fn names_another_movie(file: &mut std::fs::File) -> std::io::Result<bool> {
    use std::io::{Read, Seek, SeekFrom};
    const INDEX_MAX: u64 = 64 * 1024 * 1024;
    let length = file.metadata()?.len();
    let mut at = 0;
    while at + 8 <= length {
        file.seek(SeekFrom::Start(at))?;
        let mut head = [0; 8];
        file.read_exact(&mut head)?;
        let size = match u32::from_be_bytes([head[0], head[1], head[2], head[3]]) {
            0 => length - at,
            1 => {
                let mut long = [0; 8];
                file.read_exact(&mut long)?;
                u64::from_be_bytes(long)
            }
            size => u64::from(size),
        };
        if size < 8 {
            break;
        }
        if &head[4..] == b"moov" {
            if size > INDEX_MAX {
                return Ok(true);
            }
            let mut index = Vec::new();
            file.seek(SeekFrom::Start(at))?;
            file.take(size).read_to_end(&mut index)?;
            if index
                .windows(4)
                .any(|part| part == b"rmra" || part == b"cmov")
            {
                return Ok(true);
            }
        }
        let Some(next) = at.checked_add(size) else {
            break;
        };
        at = next;
    }
    Ok(false)
}

/// The name ending for a video kept without one.
pub fn video_extension(path: &Path) -> &'static str {
    match mime_of(path).as_deref() {
        Some("video/webm") => "webm",
        Some("video/quicktime") => "mov",
        Some(mime) if mime.ends_with("matroska") => "mkv",
        _ => "mp4",
    }
}

/// Removes the files in `directory` last changed `keep` or longer before `now`.
pub fn remove_older(directory: &Path, keep: Duration, now: SystemTime) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let old = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .is_ok_and(|changed| now.duration_since(changed).is_ok_and(|age| age >= keep));
        if old && entry.path().is_file() {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

pub fn downloadable(card: &FileCard) -> bool {
    card.kind != FileKind::Loop
}

/// Whether Office for the web opens the file: the Word, Excel, OneNote and PowerPoint types with a
/// view mode in Microsoft's "Office for the web service description" (Supported file types), and
/// the Visio drawings Visio for the web views. Excel templates (.xlt, .xltx) and PowerPoint
/// add-ins have no view mode there, so they stay plain files.
pub fn is_office_document(name: &str) -> bool {
    // Word, Excel, OneNote, PowerPoint, Visio.
    const EXTENSIONS: [&str; 25] = [
        "docx", "doc", "docm", "dotm", "dotx", "odt", "xlsx", "xlsb", "xls", "xlsm", "ods", "one",
        "pptx", "ppsx", "ppt", "pps", "pot", "potx", "pptm", "potm", "ppsm", "odp", "vsdx", "vsd",
        "vsdm",
    ];
    name.rsplit_once('.').is_some_and(|(_, extension)| {
        EXTENSIONS
            .iter()
            .any(|office| office.eq_ignore_ascii_case(extension))
    })
}

/// What Open in Browser opens for the file `name` at `url`: its Office for the web link
/// (`office_web_url`), else its link.
pub fn browser_url(name: &str, url: &str) -> String {
    office_web_url(name, url).unwrap_or_else(|| url.to_owned())
}

/// The link that opens the Office document `name` at `url` in Office for the web, as Teams' "Open
/// in browser" does, when it is in SharePoint or OneDrive for work or school. Its Office for the
/// web page (`Doc.aspx`, the driveItem webUrl of a library file: "For supported Office file types,
/// webUrl points to a URL that opens the document in Office for the web", Microsoft Learn "Open
/// Office files from your app"; its `action=default` lets Office choose the mode), a sharing link
/// (`/:w:/…`) and a link with `web=1` open as they are. A file link (a message's attachment) gets
/// SharePoint's `web=1`, as the plain link may just download it; its path is encoded again, as a
/// message may carry it unencoded ("Chat Files/50% plan.pptx"). `None` for other files and hosts,
/// version links (`/_vti_history/`, which `web=1` breaks) and a link whose last part is not an
/// Office file, such as an unencoded name with `#` or `?` that the link's syntax cuts short.
pub fn office_web_url(name: &str, url: &str) -> Option<String> {
    const OFFICE_PAGES: [&str; 5] = [
        "/_layouts/15/doc.aspx",
        "/_layouts/15/doc2.aspx",
        "/_layouts/15/wopiframe.aspx",
        "/_layouts/15/wopiframe2.aspx",
        "/_layouts/15/xlviewer.aspx",
    ];
    if !is_office_document(name) {
        return None;
    }
    let mut parsed = url::Url::parse(url.trim()).ok()?;
    let sharepoint = parsed.scheme() == "https"
        && parsed
            .host_str()
            .is_some_and(|host| host.ends_with(".sharepoint.com"));
    if !sharepoint {
        return None;
    }
    let path = parsed.path().to_ascii_lowercase();
    let sharing_link = path.split('/').nth(1).is_some_and(|segment| {
        segment.len() > 2 && segment.starts_with(':') && segment.ends_with(':')
    });
    if sharing_link || OFFICE_PAGES.iter().any(|page| path.ends_with(page)) {
        return Some(url.to_owned());
    }
    let segments: Vec<String> = parsed
        .path_segments()?
        .map(|segment| percent_decode_str(segment).decode_utf8_lossy().into_owned())
        .collect();
    if path.contains("/_vti_history/")
        || !segments.last().is_some_and(|file| is_office_document(file))
    {
        return None;
    }
    let mut query: Vec<&str> = Vec::new();
    for pair in parsed.query().unwrap_or_default().split('&') {
        let key = pair.split_once('=').map_or(pair, |(key, _)| key);
        if pair.eq_ignore_ascii_case("web=1") {
            return Some(url.to_owned());
        }
        if !pair.is_empty() && !key.eq_ignore_ascii_case("web") {
            query.push(pair);
        }
    }
    query.push("web=1");
    let query = query.join("&");
    parsed.path_segments_mut().ok()?.clear().extend(&segments);
    parsed.set_query(Some(&query));
    Some(parsed.into())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Filter {
    All,
    Files,
    Links,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Content {
    File(FileCard),
    Link(String),
}

/// Something shared in a message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedItem {
    pub content: Content,
    pub author: String,
    /// The post it was shared in: its subject or its first words.
    pub post_label: String,
    /// The text of the message it was shared in.
    pub message_text: String,
    /// A link's title from its preview, when the message has one for it.
    pub link_title: Option<String>,
    pub message_id: String,
    pub created_at: DateTime<Utc>,
}

impl SharedItem {
    pub fn name(&self) -> &str {
        match &self.content {
            Content::File(card) => &card.name,
            Content::Link(url) => url,
        }
    }

    pub fn matches(&self, filter: Filter) -> bool {
        matches!(
            (filter, &self.content),
            (Filter::All, _)
                | (Filter::Files, Content::File(_))
                | (Filter::Links, Content::Link(_))
        )
    }

    /// What a search finds it by: the file's name or the link with its title, who shared it,
    /// the post and the message's text.
    pub fn search_text(&self) -> String {
        search_text([
            self.name(),
            self.link_title.as_deref().unwrap_or_default(),
            &self.author,
            &self.post_label,
            &self.message_text,
        ])
    }
}

/// Text as a search compares it: without case and accents, so "resume" finds "Résumé", "lodz"
/// finds "Łódź" and "strasse" finds "Straße". Only the accents of the Latin, Greek and Cyrillic
/// letters go (Combining Diacritical Marks); other scripts' marks, such as Hindi vowel signs,
/// stay.
pub fn fold(text: &str) -> String {
    let decomposed = gtk::glib::normalize(text, gtk::glib::NormalizeMode::All);
    let mut folded = String::new();
    for character in gtk::glib::casefold(decomposed).chars() {
        match character {
            '\u{300}'..='\u{36f}' => {}
            'ø' => folded.push('o'),
            'ł' => folded.push('l'),
            'đ' => folded.push('d'),
            'ı' => folded.push('i'),
            'æ' => folded.push_str("ae"),
            'œ' => folded.push_str("oe"),
            'ß' => folded.push_str("ss"),
            _ => folded.push(character),
        }
    }
    gtk::glib::normalize(folded, gtk::glib::NormalizeMode::DefaultCompose).into()
}

/// What a search looks through, folded once: one field per line, so no word spans two.
pub fn search_text<'a>(fields: impl IntoIterator<Item = &'a str>) -> String {
    fold(&fields.into_iter().collect::<Vec<_>>().join("\n"))
}

/// A search as typed. Every word must be found, each in any field; no words find everything.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Query {
    words: Vec<String>,
}

impl Query {
    pub fn new(text: &str) -> Query {
        Query {
            words: fold(text).split_whitespace().map(str::to_owned).collect(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.words.is_empty()
    }

    /// Whether `text`, from `search_text`, holds every word.
    pub fn finds(&self, text: &str) -> bool {
        self.words.iter().all(|word| text.contains(word.as_str()))
    }
}

fn post_label(root: Option<&MessageRecord>) -> String {
    let Some(root) = root else {
        return String::new();
    };
    if let Some(subject) = root
        .subject
        .as_deref()
        .filter(|subject| !subject.is_empty())
    {
        return subject.to_owned();
    }
    let text = teams_core::preview_text(&root.body_html).unwrap_or_default();
    let words: Vec<&str> = text.split_whitespace().collect();
    let shown = words[..words.len().min(EXCERPT_WORDS)].join(" ");
    if words.len() > EXCERPT_WORDS {
        format!("{shown} …")
    } else {
        shown
    }
}

/// Files and links of the messages, newest first.
pub fn shared_items(records: &[MessageRecord]) -> Vec<SharedItem> {
    let roots: std::collections::HashMap<&str, &MessageRecord> = records
        .iter()
        .filter(|record| record.reply_to_id.is_none())
        .map(|record| (record.message_id.as_str(), record))
        .collect();
    let mut items = Vec::new();
    for record in records.iter().filter(|record| !record.deleted) {
        let contents: Vec<Content> = teams_core::files(record)
            .into_iter()
            .map(Content::File)
            .chain(
                teams_core::public_links(record)
                    .into_iter()
                    .map(Content::Link),
            )
            .collect();
        if contents.is_empty() {
            continue;
        }
        let root = match record.reply_to_id.as_deref() {
            Some(root_id) => roots.get(root_id).copied(),
            None => Some(record),
        };
        let label = post_label(root);
        let author = record.sender_name.clone().unwrap_or_default();
        let message_text = teams_core::readable_text(record);
        let preview = teams_core::link_preview(record);
        items.extend(contents.into_iter().map(|content| {
            let link_title = match &content {
                Content::Link(url) => preview
                    .as_ref()
                    .filter(|preview| same_link(&preview.url, url))
                    .and_then(|preview| preview.title.clone()),
                Content::File(_) => None,
            };
            SharedItem {
                content,
                author: author.clone(),
                post_label: label.clone(),
                message_text: message_text.clone(),
                link_title,
                message_id: record.message_id.clone(),
                created_at: record.created_at,
            }
        }));
    }
    items.sort_by_key(|item| std::cmp::Reverse(item.created_at));
    items
}

/// The same link, as Rusty Teams matches a preview to its link: case and a last slash aside.
fn same_link(first: &str, second: &str) -> bool {
    first
        .trim()
        .trim_end_matches('/')
        .eq_ignore_ascii_case(second.trim().trim_end_matches('/'))
}

/// "This week" for the last seven days, else "Earlier".
pub fn group_label(created_at: DateTime<Utc>, today: NaiveDate) -> String {
    let day = created_at.with_timezone(&Local).date_naive();
    if (today - day).num_days() <= WEEK_DAYS {
        gettext("This week")
    } else {
        gettext("Earlier")
    }
}

/// A library file for the engine: the listing's download link while it is fresh, else the engine
/// looks the file up (Rusty Teams' `library_file`).
/// Wall-clock times: a monotonic clock stands still while the computer sleeps.
pub fn library_file(
    entry: &DriveEntry,
    listed_at: Option<SystemTime>,
    now: SystemTime,
) -> LibraryFile {
    let fresh = listed_at.is_some_and(|listed_at| {
        now.duration_since(listed_at)
            .is_ok_and(|age| age < DOWNLOAD_URL_LIFETIME)
    });
    LibraryFile {
        drive_id: entry.drive_id.clone(),
        item_id: entry.id.clone(),
        name: entry.name.clone(),
        size: entry.size,
        cached_url: entry.download_url.clone().filter(|_| fresh),
        version_id: None,
    }
}

/// Why SharePoint would refuse `name` for a folder, if it would ("Restrictions and limitations
/// in OneDrive and SharePoint"); `None` when it is fine.
pub fn folder_name_problem(name: &str) -> Option<String> {
    const FORBIDDEN: [char; 9] = ['"', '*', ':', '<', '>', '?', '/', '\\', '|'];
    const RESERVED: [&str; 5] = [".lock", "CON", "PRN", "AUX", "NUL"];
    if name.trim().is_empty() {
        return Some(gettext("Enter a name"));
    }
    if name.contains(FORBIDDEN) {
        return Some(gettext("A name can't contain \" * : < > ? / \\ |"));
    }
    if name.starts_with(' ') || name.ends_with(' ') {
        return Some(gettext("A name can't start or end with a space"));
    }
    if name.ends_with('.') {
        return Some(gettext("A name can't end with a period"));
    }
    let upper = name.to_ascii_uppercase();
    let device = |prefix: &str| {
        upper
            .strip_prefix(prefix)
            .is_some_and(|rest| matches!(rest.as_bytes(), [b'0'..=b'9']))
    };
    if name.starts_with("~$")
        || RESERVED
            .iter()
            .any(|reserved| upper == reserved.to_ascii_uppercase())
        || device("COM")
        || device("LPT")
        || upper == "DESKTOP.INI"
        || upper.contains("_VTI_")
    {
        return Some(gettext("SharePoint doesn't allow this name"));
    }
    None
}

/// "1 item", "12 items".
pub fn count_label(count: u64) -> String {
    trn!("{count} item", "{count} items", count, count = count)
}

/// A folder's item count, else the file's size.
pub fn entry_size_label(entry: &DriveEntry) -> String {
    match entry.child_count {
        Some(count) => count_label(count),
        None => size_label(entry.size),
    }
}

/// Folders first, then by name as a person reads it: case and accents only break ties, so
/// "Évaluation" sorts with the E names (`store::name_sort_key`, Rusty Teams #1021).
pub fn sorted_entries(mut entries: Vec<DriveEntry>) -> Vec<DriveEntry> {
    entries.sort_by_cached_key(|entry| (!entry.is_folder(), store::name_sort_key(&entry.name)));
    entries
}

/// What a library row says under the name: "Yesterday by Mei Lin · 47 KB".
pub fn entry_subtitle(entry: &DriveEntry, now: DateTime<Local>, clock: Clock) -> String {
    let by = entry
        .modified_by
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty());
    let modified = match (entry.modified_at, by) {
        (Some(at), Some(name)) => tr!(
            "{time} by {name}",
            time = list_time(at, now, clock),
            name = name,
        ),
        (Some(at), None) => list_time(at, now, clock),
        (None, Some(name)) => name.to_owned(),
        (None, None) => String::new(),
    };
    let size = entry_size_label(entry);
    if modified.is_empty() {
        size
    } else {
        format!("{modified} \u{b7} {size}")
    }
}

/// A version's line: when, by whom and its size, as far as known.
pub fn version_subtitle(version: &DriveItemVersion, clock: Clock) -> String {
    let at = version
        .modified_at
        .map(|at| list_time(at, Local::now(), clock));
    let size = version.size.map(size_label);
    [at, version.modified_by.clone(), size]
        .into_iter()
        .flatten()
        .filter(|part| !part.trim().is_empty())
        .collect::<Vec<_>>()
        .join(" \u{b7} ")
}

/// What a search finds a library entry by: its name and who changed it last.
pub fn entry_search_text(entry: &DriveEntry) -> String {
    search_text([
        entry.name.as_str(),
        entry.modified_by.as_deref().unwrap_or_default(),
    ])
}

/// A folder's icon, or the file's by its kind.
pub fn entry_icon(entry: &DriveEntry) -> &'static str {
    if entry.is_folder() {
        "folder-symbolic"
    } else {
        icon_name(FileKind::from_name(&entry.name))
    }
}

/// A library file as a file card: its kind, size and link.
pub fn library_card(entry: &DriveEntry) -> FileCard {
    FileCard {
        kind: FileKind::from_name(&entry.name),
        name: entry.name.clone(),
        content_type: None,
        size: Some(entry.size),
        open_url: entry.web_url.clone(),
    }
}

/// Where the demo keeps the picture with this id, in the temp folder.
pub fn demo_picture_path(id: &str) -> Option<std::path::PathBuf> {
    let directory = std::env::temp_dir().join(format!("{}-demo-images", crate::paths::scope()));
    std::fs::create_dir_all(&directory).ok()?;
    Some(directory.join(format!("whiteboard-{}.png", safe_file_name(id))))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, child_count: Option<u64>, size: u64) -> DriveEntry {
        DriveEntry {
            drive_id: "drive".to_owned(),
            id: format!("id-{name}"),
            name: name.to_owned(),
            web_url: format!("https://example.com/{name}"),
            size,
            modified_at: None,
            modified_by: None,
            child_count,
            folder_color: None,
            download_url: None,
            parent_item_id: None,
            e_tag: None,
        }
    }

    fn atom(kind: &[u8; 4], content: &[u8]) -> Vec<u8> {
        let size = (content.len() as u32 + 8).to_be_bytes();
        [&size, kind.as_slice(), content].concat()
    }

    #[test]
    fn a_video_is_one_by_its_bytes_and_names_no_other() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("holiday.mp4");
        let check = |bytes: &[u8]| {
            std::fs::write(&path, bytes).unwrap();
            is_video(&path)
        };
        let index = atom(b"moov", &atom(b"mvhd", &[0; 100]));
        for brand in [b"isom", b"avc1", b"dash", b"XAVC", b"qt  "] {
            let kind = atom(b"ftyp", &[brand.as_slice(), &[0; 4], brand].concat());
            assert!(check(&[kind, index.clone()].concat()));
        }
        assert!(check(&[atom(b"wide", b""), index.clone()].concat()));
        assert!(check(
            b"\x1a\x45\xdf\xa3\x01\0\0\0\0\0\0\x1f\x42\x86\x81\x01\x42\x82\x84webm"
        ));

        let address = atom(b"rdrf", b"\0\0\0\0url \0\0\0\x10http://x.test/a\0");
        let other = atom(b"moov", &atom(b"rmra", &atom(b"rmda", &address)));
        let kind = atom(b"ftyp", b"qt  \0\0\0\0qt  ");
        assert!(!check(&[kind.clone(), other.clone()].concat()));
        assert!(!check(&[kind.clone(), index, other].concat()));
        assert!(!check(
            &[kind, atom(b"moov", &atom(b"cmov", b"packed"))].concat()
        ));
        assert!(!check(b"#EXTM3U\n#EXTINF:10,\nhttp://x.test/a.ts\n"));
        assert!(!check(b"#EXTM4U\nhttp://x.test/a.mp4\n"));
        assert!(!check(b"just text in a file called a video"));
        assert!(!check(b""));
    }

    #[test]
    fn folders_sort_before_files_by_name() {
        let sorted = sorted_entries(vec![
            entry("b.pdf", None, 1),
            entry("Zeta", Some(0), 0),
            entry("a.pdf", None, 1),
            entry("alpha", Some(0), 0),
        ]);
        let names: Vec<&str> = sorted.iter().map(|entry| entry.name.as_str()).collect();
        assert_eq!(names, ["alpha", "Zeta", "a.pdf", "b.pdf"]);
    }

    #[test]
    fn names_with_an_accent_sort_under_their_letter() {
        let sorted = sorted_entries(vec![
            entry("Zahlen.xlsx", None, 1),
            entry("Évaluation.docx", None, 1),
            entry("Fiche.pdf", None, 1),
            entry("ellipse.svg", None, 1),
            entry("Zeitplan", Some(0), 0),
            entry("Übersicht", Some(0), 0),
        ]);
        let names: Vec<&str> = sorted.iter().map(|entry| entry.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "Übersicht",
                "Zeitplan",
                "ellipse.svg",
                "Évaluation.docx",
                "Fiche.pdf",
                "Zahlen.xlsx"
            ]
        );
    }

    #[test]
    fn library_sizes_and_item_counts() {
        assert_eq!(entry_size_label(&entry("a", Some(0), 0)), "0 items");
        assert_eq!(entry_size_label(&entry("a", Some(1), 0)), "1 item");
        assert_eq!(entry_size_label(&entry("a", Some(12), 0)), "12 items");
        assert_eq!(entry_size_label(&entry("a.pdf", None, 48_213)), "47 KB");
        assert_eq!(entry_icon(&entry("a", Some(0), 0)), "folder-symbolic");
        assert_eq!(
            entry_icon(&entry("Budget.xlsx", None, 1)),
            "x-office-spreadsheet-symbolic"
        );
    }

    #[test]
    fn library_rows_say_when_who_and_how_big() {
        let now = chrono::TimeZone::from_local_datetime(
            &Local,
            &NaiveDate::from_ymd_opt(2026, 12, 14)
                .unwrap()
                .and_hms_opt(15, 0, 0)
                .unwrap(),
        )
        .unwrap();
        let yesterday = (now - chrono::Duration::days(1)).with_timezone(&Utc);
        let mut file = entry("Plan.pdf", None, 48_213);
        assert_eq!(entry_subtitle(&file, now, Clock::Hours24), "47 KB");
        file.modified_at = Some(yesterday);
        assert_eq!(
            entry_subtitle(&file, now, Clock::Hours24),
            "Yesterday \u{b7} 47 KB"
        );
        file.modified_by = Some("Mei Lin".to_owned());
        assert_eq!(
            entry_subtitle(&file, now, Clock::Hours24),
            "Yesterday by Mei Lin \u{b7} 47 KB"
        );
        let mut folder = entry("Design", Some(2), 0);
        folder.modified_by = Some("Jonas Weber".to_owned());
        assert_eq!(
            entry_subtitle(&folder, now, Clock::Hours24),
            "Jonas Weber \u{b7} 2 items"
        );
    }

    #[test]
    fn a_listed_download_link_is_used_until_it_nearly_expires() {
        let mut listed = entry("a.pdf", None, 5);
        listed.download_url = Some("https://example.com/download/a".to_owned());
        let start = SystemTime::now();
        let url = |minutes: u64| {
            library_file(
                &listed,
                Some(start),
                start + Duration::from_secs(minutes * 60),
            )
            .cached_url
        };
        assert_eq!(url(49).as_deref(), Some("https://example.com/download/a"));
        assert_eq!(url(51), None);
        assert_eq!(library_file(&listed, None, start).cached_url, None);
        let card = library_card(&listed);
        assert_eq!(card.kind, FileKind::Pdf);
        assert_eq!(card.open_url, "https://example.com/a.pdf");
    }

    #[test]
    fn names_are_safe_and_numbered_before_the_extension() {
        assert_eq!(safe_file_name("a/b:c?.pdf"), "a_b_c_.pdf");
        assert_eq!(safe_file_name("  ..."), "download");
        assert_eq!(numbered_name("report.pdf", 0), "report.pdf");
        assert_eq!(numbered_name("report.pdf", 2), "report (2).pdf");
        assert_eq!(numbered_name("archive", 1), "archive (1)");
        let folder = tempfile::tempdir().expect("temp dir");
        std::fs::write(folder.path().join("plan.pdf"), b"x").expect("write");
        assert_eq!(free_name(folder.path(), "plan.pdf"), "plan (1).pdf");
        assert_eq!(free_name(folder.path(), "other.pdf"), "other.pdf");
    }

    #[test]
    fn sizes_use_binary_units() {
        assert_eq!(size_label(900), "900 B");
        assert_eq!(size_label(48_213), "47 KB");
        assert_eq!(size_label(5 * 1024 * 1024 + 300_000), "5.3 MB");
        assert_eq!(size_label(2 * 1024 * 1024), "2 MB");
    }

    #[test]
    fn cards_say_the_kind_and_size_and_loop_stays_in_the_browser() {
        let card = |kind, size| FileCard {
            name: "x".to_owned(),
            kind,
            content_type: None,
            size,
            open_url: "https://example.com/x".to_owned(),
        };
        assert_eq!(
            description(&card(FileKind::Pdf, Some(2_306_867))),
            "PDF document \u{b7} 2.2 MB"
        );
        assert_eq!(
            description(&card(FileKind::Excel, None)),
            "Excel spreadsheet"
        );
        assert!(downloadable(&card(FileKind::Word, None)));
        assert!(!downloadable(&card(FileKind::Loop, None)));
    }

    #[test]
    fn office_documents_are_the_types_office_for_the_web_opens() {
        for name in [
            "Plan.docx",
            "old.DOC",
            "macro.docm",
            "letter.dotx",
            "notes.odt",
            "Budget.xlsx",
            "big.xlsb",
            "legacy.xls",
            "tool.xlsm",
            "Section.one",
            "Deck.pptx",
            "show.ppsx",
            "theme.potx",
            "Flow.vsdx",
            "old.vsd",
        ] {
            assert!(is_office_document(name), "{name}");
        }
        for name in [
            "Rollout-Plan.pdf",
            "data.csv",
            "template.xltx",
            "addin.ppam",
            "shot.png",
            "docx",
            "Plan.docx.zip",
            "",
        ] {
            assert!(!is_office_document(name), "{name}");
        }
    }

    #[test]
    fn office_files_on_sharepoint_open_in_office_for_the_web() {
        let chat = "https://contoso-my.sharepoint.com/personal/ann_contoso_com/Documents/Microsoft Teams Chat Files/Plan.docx";
        assert_eq!(
            browser_url("Plan.docx", chat),
            "https://contoso-my.sharepoint.com/personal/ann_contoso_com/Documents/Microsoft%20Teams%20Chat%20Files/Plan.docx?web=1"
        );
        assert_eq!(
            browser_url(
                "Präsentation.pptx",
                "https://contoso.sharepoint.com/sites/Dev/Shared%20Documents/General/Pr%C3%A4sentation.pptx"
            ),
            "https://contoso.sharepoint.com/sites/Dev/Shared%20Documents/General/Pr%C3%A4sentation.pptx?web=1"
        );
        assert_eq!(
            browser_url(
                "Präsentation.pptx",
                "https://contoso.sharepoint.com/s/Präsentation.pptx"
            ),
            "https://contoso.sharepoint.com/s/Pr%C3%A4sentation.pptx?web=1"
        );
    }

    #[test]
    fn web_1_keeps_the_other_query_parameters_and_comes_once() {
        let base = "https://contoso.sharepoint.com/sites/Dev/Shared%20Documents/a.xlsx";
        assert_eq!(
            browser_url("a.xlsx", &format!("{base}?csf=1&e=a%26b")),
            format!("{base}?csf=1&e=a%26b&web=1")
        );
        for already in [format!("{base}?web=1"), format!("{base}?csf=1&WEB=1")] {
            assert_eq!(browser_url("a.xlsx", &already), already);
        }
        assert_eq!(
            browser_url("a.xlsx", &format!("{base}?web=0&csf=1")),
            format!("{base}?csf=1&web=1")
        );
        assert_eq!(
            browser_url("a.xlsx", &format!("{base}?#Sheet2")),
            format!("{base}?web=1#Sheet2")
        );
    }

    #[test]
    fn office_web_pages_and_sharing_links_open_as_they_are() {
        for (name, url) in [
            (
                "Budget.xlsx",
                "https://contoso.sharepoint.com/sites/Dev/_layouts/15/Doc.aspx?sourcedoc=%7B1D2C%7D&file=Budget.xlsx&action=default&mobileredirect=true",
            ),
            (
                "Plan.docx",
                "https://contoso.sharepoint.com/:w:/s/Dev/EaBcDeF?e=x1y2",
            ),
        ] {
            assert_eq!(office_web_url(name, url).as_deref(), Some(url));
        }
    }

    #[test]
    fn other_files_and_hosts_keep_their_link() {
        for (name, url) in [
            (
                "Plan.docx",
                "https://contoso.sharepoint.com/sites/Dev/_vti_history/512/Shared%20Documents/Plan.docx",
            ),
            (
                "Plan.docx",
                "https://contoso.sharepoint.com/sites/Dev/_layouts/15/download.aspx?UniqueId=1",
            ),
            (
                "Rollout-Plan.pdf",
                "https://contoso.sharepoint.com/sites/Dev/Shared%20Documents/Rollout-Plan.pdf",
            ),
            (
                "Release-Checklist-Q4.xlsx",
                "https://example.com/files/Release-Checklist-Q4.xlsx",
            ),
            ("Plan.docx", "https://onedrive.live.com/?cid=1&id=1%21105"),
            ("Plan.docx", "https://1drv.ms/w/s!AbCdEf"),
            (
                "Plan.docx",
                "https://contoso.sharepoint.com.example.net/a/Plan.docx",
            ),
            (
                "Plan.docx",
                "https://evil.example?x.sharepoint.com/Plan.docx",
            ),
            (
                "Plan.docx",
                "http://contoso.sharepoint.com/sites/Dev/Plan.docx",
            ),
            ("Plan.docx", "not a link"),
        ] {
            assert_eq!(office_web_url(name, url), None, "{url}");
            assert_eq!(browser_url(name, url), url, "{url}");
        }
    }

    #[test]
    fn link_characters_in_a_name_are_encoded_or_left_to_the_download() {
        let chat = "https://contoso-my.sharepoint.com/personal/ann_contoso_com/Documents/Microsoft Teams Chat Files";
        let web = "https://contoso-my.sharepoint.com/personal/ann_contoso_com/Documents/Microsoft%20Teams%20Chat%20Files";
        assert_eq!(
            office_web_url("50% plan.pptx", &format!("{chat}/50% plan.pptx")),
            Some(format!("{web}/50%25%20plan.pptx?web=1"))
        );
        assert_eq!(
            office_web_url("Résumé 2027.docx", &format!("{chat}/Résumé 2027.docx")),
            Some(format!("{web}/R%C3%A9sum%C3%A9%202027.docx?web=1"))
        );
        assert_eq!(
            office_web_url("C# notes.docx", &format!("{web}/C%23%20notes.docx")),
            Some(format!("{web}/C%23%20notes.docx?web=1"))
        );
        assert_eq!(
            office_web_url("Q&A?.xlsx", &format!("{web}/Q%26A%3F.xlsx")),
            Some(format!("{web}/Q&A%3F.xlsx?web=1"))
        );
        // Unencoded, `#` and `?` cut the name short: the click downloads it, as before.
        for name in ["C# notes.docx", "Q&A?.xlsx"] {
            let url = format!("{chat}/{name}");
            assert_eq!(office_web_url(name, &url), None, "{url}");
            assert_eq!(browser_url(name, &url), url);
        }
    }

    #[test]
    fn the_browser_link_still_goes_through_the_link_check() {
        let opened = browser_url(
            "Plan.docx",
            "https://contoso.sharepoint.com/sites/Dev/Shared%20Documents/Plan.docx",
        );
        assert_eq!(
            crate::open_link::openable_url(&opened).as_deref(),
            Some(opened.as_str())
        );
        for refused in [
            "file:///C:/Users/a/Plan.docx",
            "\\\\203.0.113.5\\s\\Plan.docx",
            "smb://contoso.sharepoint.com/s/Plan.docx",
        ] {
            let url = browser_url("Plan.docx", refused);
            assert_eq!(url, refused);
            assert_eq!(crate::open_link::openable_url(&url), None, "{url}");
        }
    }

    #[test]
    fn the_last_seven_days_are_this_week() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 14).unwrap();
        let at = |day| {
            chrono::TimeZone::from_local_datetime(
                &Local,
                &NaiveDate::from_ymd_opt(2026, 12, day)
                    .unwrap()
                    .and_hms_opt(12, 0, 0)
                    .unwrap(),
            )
            .unwrap()
            .with_timezone(&Utc)
        };
        assert_eq!(group_label(at(14), today), "This week");
        assert_eq!(group_label(at(8), today), "This week");
        assert_eq!(group_label(at(7), today), "Earlier");
    }

    fn record(id: &str, minute: u32, body: &str, attachments: &str) -> MessageRecord {
        MessageRecord {
            conversation_id: "c".to_owned(),
            message_id: id.to_owned(),
            sender_name: Some("Ana".to_owned()),
            created_at: chrono::TimeZone::with_ymd_and_hms(&Utc, 2026, 12, 1, 10, minute, 0)
                .unwrap(),
            body_html: body.to_owned(),
            attachments_json: attachments.to_owned(),
            reactions_json: "[]".to_owned(),
            mentions_json: "[]".to_owned(),
            links_json: "[]".to_owned(),
            ..MessageRecord::default()
        }
    }

    const PLAN_PDF: &str = r#"[{"content_type":"reference","name":"Plan.pdf","url":"https://example.com/plan.pdf","text":null,"size":2306867}]"#;

    #[test]
    fn shared_items_list_files_and_links_newest_first() {
        let records = vec![
            record("1", 1, "<p>The plan</p>", PLAN_PDF),
            record(
                "2",
                2,
                r#"<p>See <a href="https://example.com/doc">the doc</a></p>"#,
                "[]",
            ),
        ];
        let items = shared_items(&records);
        assert_eq!(items.len(), 2);
        assert!(
            matches!(&items[0].content, Content::Link(url) if url.starts_with("https://example.com/doc"))
        );
        assert_eq!(items[1].name(), "Plan.pdf");
        assert_eq!(items[1].post_label, "The plan");
        assert!(items[1].matches(Filter::Files) && !items[1].matches(Filter::Links));
    }

    #[test]
    fn a_search_ignores_case_and_accents() {
        assert_eq!(fold("Résumé ÜBERBLICK"), "resume uberblick");
        assert_eq!(fold("Straße"), "strasse");
        assert_eq!(fold("ＰＬＡＮ ﬁnal"), "plan final");
        let found = |query: &str, text: &str| Query::new(query).finds(&search_text([text]));
        assert!(found("resume", "Résumé.docx"));
        assert!(found("RÉSUMÉ", "resume.docx"));
        assert!(found("zoe", "Zoë Brontë"));
        assert!(found("Plan", "Rollout-plan.PDF"));
        assert!(!found("plane", "Rollout-Plan.pdf"));
    }

    #[test]
    fn letters_without_a_combining_accent_fold_too() {
        assert_eq!(fold("Łódź"), "lodz");
        assert_eq!(fold("Søren Ærø"), "soren aero");
        assert_eq!(fold("Đorđe Œuvre Işık"), "dorde oeuvre isik");
        assert!(Query::new("lodz").finds(&search_text(["Łódź-Plan.pdf"])));
    }

    #[test]
    fn other_scripts_keep_their_marks() {
        // Hindi vowel signs and Japanese voicing marks are part of the letter.
        assert_eq!(fold("हिन्दी"), "हिन्दी");
        assert_eq!(fold("ガイド"), "ガイド");
        let hindi = search_text(["हिन्दी-योजना.docx"]);
        assert!(Query::new("हिन्दी").finds(&hindi));
        assert!(!Query::new("हन्द").finds(&hindi));
        assert!(!Query::new("カイ").finds(&search_text(["ガイド.pdf"])));
    }

    #[test]
    fn every_word_of_a_search_must_be_found_in_any_field() {
        let text = search_text(["Rollout-Plan.pdf", "Mei Lin"]);
        assert!(Query::new("plan mei").finds(&text));
        assert!(Query::new("  mei   rollout ").finds(&text));
        assert!(!Query::new("plan jonas").finds(&text));
        // A word does not run on from one field into the next.
        assert!(!Query::new("pdfmei").finds(&text));
    }

    #[test]
    fn an_empty_search_finds_everything() {
        for query in ["", "   ", "\t\n"] {
            let query = Query::new(query);
            assert!(query.is_empty());
            assert!(query.finds(""));
            assert!(query.finds(&search_text(["Plan.pdf"])));
        }
        assert!(!Query::new("plan").is_empty());
    }

    #[test]
    fn shared_items_are_found_by_name_sender_link_and_message() {
        let preview = teams_core::LinkPreview {
            url: "https://www.github.com/conflux/releases".to_owned(),
            title: Some("Release notes 1.4".to_owned()),
            description: Some("What changed".to_owned()),
            image_url: None,
            image_width: None,
            image_height: None,
        };
        let mut linked = record(
            "2",
            2,
            r#"<p>Changelog: <a href="https://www.github.com/conflux/releases">releases</a></p>"#,
            "[]",
        );
        linked.links_json = preview.links_json();
        let long = "word ".repeat(60);
        let mut planned = record(
            "1",
            1,
            &format!("<p>Budget for the Q4 launch. {long}Signed off by finance.</p>"),
            PLAN_PDF,
        );
        planned.sender_name = Some("Tomás Díaz".to_owned());
        let items = shared_items(&[planned, linked]);
        let [link, file] = &items[..] else {
            panic!("two items: {items:?}");
        };
        let finds = |item: &SharedItem, query: &str| Query::new(query).finds(&item.search_text());
        // A link by its host, its address and its preview's title.
        assert!(finds(link, "github.com"));
        assert!(finds(link, "conflux/releases"));
        assert!(finds(link, "release notes"));
        assert!(!finds(link, "gitlab"));
        // A file by its name, who shared it and the message it came with.
        assert!(finds(file, "plan.pdf"));
        assert!(finds(file, "tomas"));
        assert!(finds(file, "DIAZ plan"));
        assert!(finds(file, "budget launch"));
        // Words after the first 200 characters count as well.
        assert!(finds(file, "finance"));
        assert!(!finds(file, "github"));
        // The file's own address is not searched: every library link holds the same words.
        assert!(!finds(file, "example.com"));
    }

    #[test]
    fn library_entries_are_found_by_name_and_who_changed_them() {
        let mut file = entry("Überblick-Q4.xlsx", None, 1);
        file.modified_by = Some("Mei Lin".to_owned());
        let text = entry_search_text(&file);
        assert!(Query::new("uberblick").finds(&text));
        assert!(Query::new("q4 mei").finds(&text));
        assert!(!Query::new("jonas").finds(&text));
        assert!(Query::new("design").finds(&entry_search_text(&entry("Design", Some(2), 0))));
    }

    #[test]
    fn folder_names_sharepoint_refuses_are_rejected() {
        for bad in [
            "",
            "  ",
            "a:b",
            "a/b",
            "a\\b",
            "a|b",
            "a*",
            "a?",
            "a\"b",
            "<a>",
            " a",
            "a ",
            "a.",
            "~$tmp",
            ".lock",
            "con",
            "NUL",
            "Com3",
            "lpt0",
            "Desktop.ini",
            "x_vti_y",
        ] {
            assert!(folder_name_problem(bad).is_some(), "{bad:?}");
        }
        for good in [
            "Design", "Q3 2024", "a.b", "COM10", "CONSOLE", "~tmp", "lock", ".hidden",
        ] {
            assert_eq!(folder_name_problem(good), None, "{good:?}");
        }
    }

    #[test]
    fn only_raster_picture_names_open_in_the_viewer() {
        // Core counts each of these a picture: by its name, or by an `image/*` content type.
        let card = |name: &str| FileCard {
            name: name.to_owned(),
            kind: FileKind::Image,
            content_type: None,
            size: None,
            open_url: String::new(),
        };
        assert!(opens_in_viewer(&card("photo.PNG")));
        assert!(opens_in_viewer(&card("scan.avif")));
        assert!(!opens_in_viewer(&card("notes.html")));
        assert!(!opens_in_viewer(&card("logo.svg")));
        assert!(!opens_in_viewer(&card("scan.tiff")));
        assert!(!opens_in_viewer(&card("photo")));
        let document = FileCard {
            kind: FileKind::Other,
            ..card("photo.png")
        };
        assert!(!opens_in_viewer(&document));
    }

    #[test]
    fn only_raster_bytes_count_as_a_picture() {
        let folder = tempfile::tempdir().unwrap();
        let write = |name: &str, bytes: &[u8]| {
            let path = folder.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            path
        };
        let png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\x06\0\0\0";
        assert!(is_raster_picture(&write("photo.png", png)));
        let gif = b"GIF89a\x01\0\x01\0\x80\0\0\0\0\0\xff\xff\xff!";
        assert!(is_raster_picture(&write("photo.gif", gif)));
        let html = b"<!DOCTYPE html><html><script>alert(1)</script></html>";
        assert!(!is_raster_picture(&write("notes.png", html)));
        let svg = b"<?xml version=\"1.0\"?><svg xmlns=\"http://www.w3.org/2000/svg\"></svg>";
        assert!(!is_raster_picture(&write("logo.png", svg)));
        assert!(!is_raster_picture(&write("empty.png", b"")));
        assert!(!is_raster_picture(&folder.path().join("missing.png")));
    }

    #[test]
    fn only_files_older_than_the_wait_are_removed() {
        let folder = tempfile::tempdir().unwrap();
        let now = SystemTime::now();
        let write = |name: &str, age: Duration| {
            let path = folder.path().join(name);
            std::fs::write(&path, b"picture").unwrap();
            let file = std::fs::File::options().write(true).open(&path).unwrap();
            file.set_modified(now - age).unwrap();
            path
        };
        let week = Duration::from_secs(7 * 24 * 3600);
        let old = write("old.png", week + Duration::from_secs(60));
        let new = write("new.png", Duration::from_secs(60));
        remove_older(folder.path(), week, now);
        assert!(!old.exists());
        assert!(new.exists());
        remove_older(&folder.path().join("missing"), week, now);
    }
}
