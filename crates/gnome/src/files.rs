//! Files and links shared in conversations, after Rusty Teams (`crates/app-base/src/downloads.rs`,
//! `channel_files.rs`, `format.rs`): where a download goes and under what name, size labels, and
//! the list of what a chat shared, newest first in "This week" and "Earlier".

use std::path::{Path, PathBuf};

use chrono::{DateTime, Local, NaiveDate, Utc};
use store::MessageRecord;
use teams_core::{FileCard, FileKind};

const FALLBACK_FILE_NAME: &str = "download";
const MAX_EXTENSION_BYTES: usize = 10;
const WEEK_DAYS: i64 = 6;
const EXCERPT_WORDS: usize = 6;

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
        format!("{bytes} B")
    } else if value < KIB * KIB {
        format!("{:.0} KB", value / KIB)
    } else {
        let megabytes = format!("{:.1}", value / (KIB * KIB));
        format!("{} MB", megabytes.trim_end_matches(".0"))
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
        FileKind::Word => "Word document",
        FileKind::Excel => "Excel spreadsheet",
        FileKind::PowerPoint => "PowerPoint",
        FileKind::Pdf => "PDF document",
        FileKind::Image => "Image",
        FileKind::Video => "Video",
        FileKind::Archive => "Archive",
        FileKind::Loop => "Loop component",
        FileKind::Other => "File",
    };
    match card.size {
        Some(size) => format!("{kind} \u{b7} {}", size_label(size)),
        None => kind.to_owned(),
    }
}

/// Loop components live in the browser only; everything else can be downloaded.
pub fn downloadable(card: &FileCard) -> bool {
    card.kind != FileKind::Loop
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
        format!("{shown} ...")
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
        let root = match record.reply_to_id.as_deref() {
            Some(root_id) => roots.get(root_id).copied(),
            None => Some(record),
        };
        let label = post_label(root);
        let author = record.sender_name.clone().unwrap_or_default();
        let contents = teams_core::files(record)
            .into_iter()
            .map(Content::File)
            .chain(
                teams_core::public_links(record)
                    .into_iter()
                    .map(Content::Link),
            );
        items.extend(contents.map(|content| SharedItem {
            content,
            author: author.clone(),
            post_label: label.clone(),
            message_id: record.message_id.clone(),
            created_at: record.created_at,
        }));
    }
    items.sort_by_key(|item| std::cmp::Reverse(item.created_at));
    items
}

/// "This week" for the last seven days, else "Earlier".
pub fn group_label(created_at: DateTime<Utc>, today: NaiveDate) -> &'static str {
    let day = created_at.with_timezone(&Local).date_naive();
    if (today - day).num_days() <= WEEK_DAYS {
        "This week"
    } else {
        "Earlier"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn shared_items_list_files_and_links_newest_first() {
        let record = |id: &str, minute: u32, body: &str, attachments: &str| MessageRecord {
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
        };
        let records = vec![
            record(
                "1",
                1,
                "<p>The plan</p>",
                r#"[{"content_type":"reference","name":"Plan.pdf","url":"https://example.com/plan.pdf","text":null,"size":2306867}]"#,
            ),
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
}
