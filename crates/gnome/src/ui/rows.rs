//! What the message list shows, built from cached records (pure, testable), and the widgets for
//! each row.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use adw::prelude::*;
use chrono::{DateTime, Local, NaiveDate, Utc};
use gtk::{gio, glib, pango};
use store::{MessageImportance, MessageRecord};

use super::Ctx;
use crate::format::{self, Clock};
use crate::i18n::{gettext, pgettext, tr, trn};
use crate::markup;
use crate::settings::ChannelPostOrder;

/// Messages from one sender within this gap share a header.
const GROUP_GAP_MINUTES: i64 = 5;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageItem {
    /// The message's thread, where the conversation has threads.
    pub thread: Option<ThreadLine>,
    pub id: String,
    pub sender_id: Option<String>,
    pub sender_name: String,
    pub time: String,
    pub markup: String,
    pub plain: String,
    pub subject: Option<String>,
    pub edited: bool,
    pub deleted: bool,
    pub own: bool,
    /// First of a run from the same sender: shows avatar, name and time.
    pub first: bool,
    pub importance: MessageImportance,
    pub reactions: Vec<Reaction>,
    /// Edit keeps only the text: a message quoting another would lose its quote.
    pub editable: bool,
    pub files: Vec<teams_core::FileCard>,
    pub images: Vec<teams_core::ImageRef>,
    pub voice_notes: Vec<teams_core::VoiceNote>,
    /// On each message you sent in a chat: whether it was seen.
    pub receipt: Option<Receipt>,
    pub saved: bool,
    /// Whether it is pinned for everyone; none where it cannot be.
    pub pinned: Option<bool>,
    /// Teams' "Forwarded" label above the message, as Rusty Teams' `forwarded` row flag.
    pub forwarded: bool,
    /// The forwarded originals, each shown as a quoted card under the forwarder's comment.
    pub forwards: Vec<Forward>,
}

/// A forwarded original, as Rusty Teams' forward quote (`forward_header`): who wrote it and when,
/// and its text, or why it cannot be shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Forward {
    pub sender_id: Option<String>,
    /// The original sender's name; Graph often gives only the id, named later by `name_forwards`.
    pub sender_name: Option<String>,
    pub time: Option<String>,
    pub markup: String,
    pub plain: String,
    pub state: teams_core::ForwardState,
}

/// teams-core's `FORWARD_LOADING_TEXT`, translated.
fn forward_loading_text() -> String {
    gettext("Loading forwarded message")
}

/// teams-core's `FORWARD_UNAVAILABLE_TEXT`, translated.
fn forward_unavailable_text() -> String {
    gettext("Original message not available")
}

/// A note of the app's own in a message: as markup in italics, and as plain text.
fn italic(text: String) -> (String, String) {
    (
        format!("<i>{}</i>", gtk::glib::markup_escape_text(&text)),
        text,
    )
}

fn forward(info: &teams_core::ForwardInfo, today: NaiveDate, clock: Clock) -> Forward {
    let (markup, plain) = match info.state {
        teams_core::ForwardState::Ready => (
            markup::spans_to_markup(&teams_core::html_to_spans(&info.content_html))
                .trim_end()
                .to_owned(),
            info.text(),
        ),
        teams_core::ForwardState::Loading => italic(forward_loading_text()),
        teams_core::ForwardState::Unavailable => italic(forward_unavailable_text()),
    };
    Forward {
        sender_id: info.sender_id.clone(),
        sender_name: info
            .sender_name
            .clone()
            .filter(|name| !name.trim().is_empty()),
        time: info.sent_at.map(|at| format::post_time(at, today, clock)),
        markup,
        plain,
        state: info.state,
    }
}

/// Names the original senders of forwards that came without a name (Graph gives the id only),
/// as Rusty Teams' `forward_sender_ids` and its name lookup: `names_of` gets the ids once.
pub fn name_forwards(
    rows: &mut [Row],
    names_of: impl FnOnce(&[String]) -> HashMap<String, String>,
) {
    let mut unnamed: Vec<String> = Vec::new();
    for forward in rows.iter().flat_map(row_forwards) {
        if forward.sender_name.is_none()
            && let Some(id) = &forward.sender_id
            && !unnamed.contains(id)
        {
            unnamed.push(id.clone());
        }
    }
    if unnamed.is_empty() {
        return;
    }
    let names = names_of(&unnamed);
    for row in rows {
        let items: Vec<&mut MessageItem> = match row {
            Row::Message(item) => vec![item],
            Row::Post { root, replies } => std::iter::once(root).chain(replies).collect(),
            _ => Vec::new(),
        };
        for forward in items.into_iter().flat_map(|item| item.forwards.iter_mut()) {
            if forward.sender_name.is_none()
                && let Some(name) = forward.sender_id.as_ref().and_then(|id| names.get(id))
            {
                forward.sender_name = Some(name.clone());
            }
        }
    }
}

fn row_forwards(row: &Row) -> Vec<&Forward> {
    match row {
        Row::Message(item) => item.forwards.iter().collect(),
        Row::Post { root, replies } => std::iter::once(root)
            .chain(replies)
            .flat_map(|item| item.forwards.iter())
            .collect(),
        _ => Vec::new(),
    }
}

/// Teams' read state of your message, in Rusty Teams' words (`receipt_label`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Receipt {
    pub seen: bool,
    /// "Sent", "Seen" (a 1:1 chat), "Seen by everyone" or "Seen by Bea" (a group): the tooltip
    /// and what screen readers say.
    pub label: String,
}

/// Rusty Teams' `receipt_label` (`crates/app-state/src/rows.rs`): "Sent" until someone read up
/// to the message; then "Seen" in a 1:1 chat, and in a group "Seen by everyone" or the names of
/// those who did. Nothing while it is not known (others' messages, channels, receipts off).
pub fn receipt(state: &teams_core::ReceiptState) -> Option<Receipt> {
    let label = match state {
        teams_core::ReceiptState::Sent => {
            return Some(Receipt {
                seen: false,
                label: pgettext("message receipt", "Sent"),
            });
        }
        teams_core::ReceiptState::Read {
            readers,
            total_others,
        } if *total_others > 1 => {
            if readers.len() >= *total_others {
                gettext("Seen by everyone")
            } else {
                let names: Vec<&str> = readers.iter().map(|reader| reader.name.as_str()).collect();
                tr!("Seen by {names}", names = names.join(", "))
            }
        }
        teams_core::ReceiptState::Read { .. } => gettext("Seen"),
        teams_core::ReceiptState::Unknown => return None,
    };
    Some(Receipt { seen: true, label })
}

/// Puts the read state on each message you sent, as Rusty Teams' message rows (`receipts` in
/// `crates/app/src/views/conversation/open.rs`); `state_of` gives it by message id.
pub fn add_receipts(rows: &mut [Row], state_of: impl Fn(&str) -> teams_core::ReceiptState) {
    for row in rows {
        if let Row::Message(item) = row
            && item.own
            && !item.deleted
        {
            item.receipt = receipt(&state_of(&item.id));
        }
    }
}

/// Puts on each message whether it is saved, and whether it is pinned or cannot be: `marks_of`
/// gives both by message id.
pub fn add_marks(rows: &mut [Row], marks_of: impl Fn(&str) -> (bool, Option<bool>)) {
    let mark = |item: &mut MessageItem| {
        if !item.deleted {
            (item.saved, item.pinned) = marks_of(&item.id);
        }
    };
    for row in rows {
        match row {
            Row::Message(item) => mark(item),
            Row::Post { root, replies } => {
                mark(root);
                replies.iter_mut().for_each(mark);
            }
            _ => {}
        }
    }
}

/// The reactions with one emoji, and the Teams reaction id a click sends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reaction {
    pub key: String,
    pub emoji: String,
    pub count: usize,
    pub mine: bool,
}

/// Teams' quick reactions on the hover bar (`TEAMS_DEFAULT_REACTIONS`).
pub fn quick_reactions() -> impl Iterator<Item = (&'static str, String)> {
    teams_core::TEAMS_DEFAULT_REACTIONS
        .iter()
        .map(|key| (*key, reaction_emoji(key)))
}

/// "Like", "Heart", "Laugh", "Surprised": the names Teams shows on its quick reactions, and
/// "Applause" on those of a call. Only for the screen: Teams gets the id.
pub fn reaction_name(key: &str) -> String {
    match key {
        "like" => pgettext("reaction", "Like"),
        "heart" => pgettext("reaction", "Heart"),
        "applause" => pgettext("reaction", "Applause"),
        "laugh" => pgettext("reaction", "Laugh"),
        "surprised" => pgettext("reaction", "Surprised"),
        other => format::capitalized(other),
    }
}

/// An emoji as drawn: symbols older than the emoji blocks, such as ❤ (U+2764), are drawn as
/// plain text unless the emoji variation sign follows them, which `reaction_emoji` leaves out
/// so reactions count together. Put it back after a lone such symbol, so it shows in colour.
pub fn shown_emoji(emoji: &str) -> String {
    let mut chars = emoji.chars();
    match (chars.next(), chars.next()) {
        (Some(only), None) if only < '\u{1F000}' && !only.is_ascii() => {
            format!("{only}\u{FE0F}")
        }
        _ => emoji.to_owned(),
    }
}

/// The emoji of a Teams reaction id: the old names, else the id is the emoji. Skin tones and
/// the emoji variation sign are left out, so they count together as in Teams.
pub fn reaction_emoji(key: &str) -> String {
    // Teams' keys for any emoji ("smile", "like-tone3"); the old names and raw emoji otherwise.
    if let Some(glyph) = chatsvc::reaction_glyph_for_key(key) {
        return glyph
            .chars()
            .filter(|c| *c != '\u{FE0F}' && !('\u{1F3FB}'..='\u{1F3FF}').contains(c))
            .collect();
    }
    let emoji = match key {
        "like" => "\u{1F44D}",
        "heart" => "\u{2764}",
        "laugh" => "\u{1F606}",
        "surprised" => "\u{1F62E}",
        "sad" => "\u{1F641}",
        "angry" => "\u{1F620}",
        other => other,
    };
    emoji
        .chars()
        .filter(|c| *c != '\u{FE0F}' && !('\u{1F3FB}'..='\u{1F3FF}').contains(c))
        .collect()
}

/// Reactions grouped by emoji in the order they came; the id is yours when you reacted, so a
/// click removes exactly yours.
fn reaction_list(record: &MessageRecord, me: Option<&str>) -> Vec<Reaction> {
    let mut list: Vec<Reaction> = Vec::new();
    for info in teams_core::reactions(record) {
        let emoji = reaction_emoji(&info.reaction_type);
        let mine = me.is_some() && info.user_id.as_deref() == me;
        match list.iter_mut().find(|reaction| reaction.emoji == emoji) {
            Some(reaction) => {
                reaction.count += 1;
                if mine {
                    reaction.mine = true;
                    reaction.key = info.reaction_type.clone();
                }
            }
            // Someone else's: a click sends Teams' name, or the emoji without their skin tone.
            None => list.push(Reaction {
                key: if info.reaction_type.is_ascii() {
                    info.reaction_type.clone()
                } else {
                    emoji.clone()
                },
                emoji,
                count: 1,
                mine,
            }),
        }
    }
    list
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Row {
    Day(String),
    Event(String),
    /// A saved recording's line ("Recording is ready"): View Recap opens the Recap at it.
    Recording {
        text: String,
        message_id: String,
        url: Option<String>,
    },
    Message(MessageItem),
    /// A channel post with the replies that are cached.
    Post {
        root: MessageItem,
        replies: Vec<MessageItem>,
    },
}

impl Row {
    /// The message the row shows, for a post its first; a day and a call's line have none.
    fn message_id(&self) -> Option<&str> {
        match self {
            Row::Message(item) | Row::Post { root: item, .. } => Some(&item.id),
            Row::Recording { message_id, .. } => Some(message_id),
            Row::Day(_) | Row::Event(_) => None,
        }
    }
}

fn is_event(record: &MessageRecord) -> bool {
    record.call_event_json.is_some()
        || teams_core::roster_event::roster_event(record).is_some()
        || (record.sender_id.is_none() && record.sender_name.is_none())
}

fn event_text(record: &MessageRecord) -> String {
    crate::system_lines::line(record)
        .unwrap_or_else(|| format::one_line(&teams_core::readable_text(record)))
}

/// An event's line; a saved recording's keeps its message id, which names it in the Recap, as
/// Rusty Teams' recording card does (`crates/app-state/src/call_rows.rs`).
fn event_row(record: &MessageRecord) -> Option<Row> {
    let text = event_text(record);
    if text.is_empty() {
        return None;
    }
    let recording = teams_core::call_event(record)
        .filter(|event| event.phase == teams_core::CallPhase::RecordingSaved)
        .and_then(|event| event.recording);
    Some(match recording {
        Some(recording) => Row::Recording {
            text,
            message_id: record.message_id.clone(),
            url: recording.url,
        },
        None => Row::Event(text),
    })
}

/// Who sent each loaded message, by message id: a reply's own copy of the quoted sender's name
/// can be wrong for a bot.
fn sender_names(records: &[MessageRecord]) -> HashMap<&str, &str> {
    records
        .iter()
        .filter_map(|record| {
            let name = record.sender_name.as_deref()?;
            (!name.trim().is_empty()).then_some((record.message_id.as_str(), name))
        })
        .collect()
}

fn item(
    record: &MessageRecord,
    senders: &HashMap<&str, &str>,
    me: Option<&str>,
    first: bool,
    today: NaiveDate,
    clock: Clock,
) -> MessageItem {
    let plain = teams_core::readable_text(record);
    // Files and pictures show below the text.
    let (files, images) = if record.deleted {
        (Vec::new(), Vec::new())
    } else {
        (teams_core::files(record), teams_core::images(record))
    };
    let voice_notes = if record.deleted {
        Vec::new()
    } else {
        teams_core::voice_notes(&teams_core::attachments(record))
    };
    // Empty for a deleted message.
    let forwards: Vec<Forward> = teams_core::forwards(record)
        .iter()
        .map(|info| forward(info, today, clock))
        .collect();
    let markup = if record.deleted {
        String::new()
    } else {
        let mut spans = teams_core::message_spans(record);
        teams_core::rename_quoted_senders(&mut spans, |id| senders.get(id).copied());
        let mut markup = markup::spans_to_markup(&spans).trim_end().to_owned();
        let shown = !files.is_empty()
            || !images.is_empty()
            || !forwards.is_empty()
            || !voice_notes.is_empty();
        if markup.is_empty() && !shown && record.attachments_json.len() > 2 {
            markup.push_str(&italic(gettext("[Attachment]")).0);
        }
        markup
    };
    let my_id = me;
    MessageItem {
        thread: None,
        id: record.message_id.clone(),
        sender_id: record.sender_id.clone(),
        sender_name: record
            .sender_name
            .clone()
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| gettext("Unknown")),
        time: format::time(record.created_at, clock),
        markup,
        plain,
        subject: record.subject.clone().filter(|subject| !subject.is_empty()),
        edited: record.edited_at.is_some() && !record.deleted,
        deleted: record.deleted,
        own: me.is_some() && record.sender_id.as_deref() == me,
        first,
        importance: record.importance,
        reactions: reaction_list(record, my_id),
        editable: editable(record),
        files,
        images,
        voice_notes,
        receipt: None,
        saved: false,
        pinned: None,
        forwarded: teams_core::is_forwarded(record),
        forwards,
    }
}

/// Edit is offered when the message box can hold all of the message: formatting it does not
/// offer (colours, sizes, tables) or a quoted message would be lost.
fn editable(record: &MessageRecord) -> bool {
    super::rich_text::body_of(record).is_some()
}

fn continues(previous: Option<&(Option<String>, DateTime<Utc>)>, record: &MessageRecord) -> bool {
    previous.is_some_and(|(sender, at)| {
        sender == &record.sender_id && (record.created_at - *at).num_minutes() < GROUP_GAP_MINUTES
    })
}

/// Chat rows: day separators, events, and messages grouped by sender.
pub fn chat_rows(
    records: &[MessageRecord],
    me: Option<&str>,
    today: NaiveDate,
    clock: Clock,
) -> Vec<Row> {
    let mut rows = Vec::with_capacity(records.len() + 8);
    let mut day: Option<NaiveDate> = None;
    let mut previous: Option<(Option<String>, DateTime<Utc>)> = None;
    let senders = sender_names(records);
    for record in records {
        let record_day = format::local_day(record.created_at);
        if day != Some(record_day) {
            rows.push(Row::Day(format::day_label(record_day, today)));
            day = Some(record_day);
            previous = None;
        }
        if is_event(record) {
            rows.extend(event_row(record));
            previous = None;
            continue;
        }
        let first = !continues(previous.as_ref(), record);
        rows.push(Row::Message(item(
            record, &senders, me, first, today, clock,
        )));
        previous = Some((record.sender_id.clone(), record.created_at));
    }
    rows
}

/// The replies of a message in a conversation with threads. They open beside it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ThreadLine {
    pub count: usize,
    /// When the newest reply came.
    pub time: String,
    /// It came since you last looked.
    pub is_new: bool,
}

/// The message whose thread this one is in, if it is a reply.
pub fn thread_of(record: &MessageRecord) -> Option<&str> {
    let root = record.reply_to_id.as_deref();
    root.filter(|root| *root != record.message_id)
}

/// Rows of a conversation with threads: the messages, and replies sent to it as well; the other
/// replies only as a count. `shared`: the replies sent to it as well, which the store keeps
/// apart from the messages. `is_new` tells of a thread's newest reply, by its root.
pub fn threaded_rows(
    records: &[MessageRecord],
    shared: &HashSet<String>,
    me: Option<&str>,
    today: NaiveDate,
    clock: Clock,
    is_new: impl Fn(&str, &MessageRecord) -> bool,
) -> Vec<Row> {
    let mut threads: HashMap<&str, (usize, &MessageRecord)> = HashMap::new();
    for record in records.iter().filter(|record| !record.deleted) {
        if let Some(root) = thread_of(record) {
            let thread = threads.entry(root).or_insert((0, record));
            thread.0 += 1;
            if record.created_at >= thread.1.created_at {
                thread.1 = record;
            }
        }
    }
    let shown: Vec<MessageRecord> = records
        .iter()
        .filter(|record| thread_of(record).is_none() || shared.contains(&record.message_id))
        .cloned()
        .collect();
    let mut rows = chat_rows(&shown, me, today, clock);
    for row in &mut rows {
        let Row::Message(item) = row else {
            continue;
        };
        let line = threads
            .get(item.id.as_str())
            .map(|(count, newest)| ThreadLine {
                count: *count,
                time: format::time(newest.created_at, clock),
                is_new: is_new(&item.id, newest),
            });
        item.thread = Some(line.unwrap_or_default());
    }
    rows
}

/// "2 replies · 10:41" under a message; opens its thread.
fn thread_button(item: &MessageItem) -> Option<gtk::Widget> {
    let thread = item.thread.as_ref().filter(|thread| thread.count > 0)?;
    let line = gtk::Box::builder().spacing(6).build();
    if thread.is_new {
        let dot = gtk::Label::builder()
            .label(gettext("New"))
            .css_classes(["caption-heading", "accent"])
            .build();
        line.append(&dot);
    }
    let count = trn!(
        "{count} reply",
        "{count} replies",
        thread.count,
        count = thread.count
    );
    let label = gtk::Label::builder()
        .label(format!("{count} · {}", thread.time))
        .css_classes(["caption"])
        .build();
    line.append(&label);
    let button = gtk::Button::builder()
        .child(&line)
        .tooltip_text(gettext("Open Thread"))
        .action_name("msg.thread")
        .action_target(&item.id.to_variant())
        .css_classes(["flat", "thread-button"])
        .build();
    Some(button.upcast())
}

/// Channel rows: one card per post with its cached replies under it, as Rusty Teams'
/// `thread_list_rows`: ordered by each post's newest activity (a reply moves its post), newest or
/// oldest first. No day separators, as there; each time names its day instead.
pub fn channel_rows(
    records: &[MessageRecord],
    me: Option<&str>,
    today: NaiveDate,
    order: ChannelPostOrder,
    clock: Clock,
) -> Vec<Row> {
    let ids: HashSet<&str> = records.iter().map(|r| r.message_id.as_str()).collect();
    let root_of = |record: &MessageRecord| -> Option<String> {
        record
            .reply_to_id
            .as_deref()
            .filter(|root| *root != record.message_id && ids.contains(root))
            .map(str::to_owned)
    };
    let mut replies: HashMap<String, Vec<&MessageRecord>> = HashMap::new();
    let mut roots = Vec::new();
    for record in records {
        match root_of(record) {
            Some(root) => replies.entry(root).or_default().push(record),
            None => roots.push(record),
        }
    }
    let activity = |root: &MessageRecord| {
        replies
            .get(&root.message_id)
            .into_iter()
            .flatten()
            .map(|reply| reply.created_at)
            .fold(root.created_at, DateTime::max)
    };
    match order {
        ChannelPostOrder::NewestFirst => {
            roots.sort_by_key(|root| std::cmp::Reverse(activity(root)))
        }
        ChannelPostOrder::OldestFirst => roots.sort_by_key(|root| activity(root)),
    }
    let senders = sender_names(records);
    let post_item = |record: &MessageRecord, first: bool| MessageItem {
        time: format::post_time(record.created_at, today, clock),
        ..item(record, &senders, me, first, today, clock)
    };
    let mut rows = Vec::new();
    for root in roots {
        if is_event(root) {
            rows.extend(event_row(root));
            continue;
        }
        let mut previous = None;
        let thread = replies
            .remove(&root.message_id)
            .unwrap_or_default()
            .into_iter()
            .filter(|reply| !is_event(reply))
            .map(|reply| {
                let first = !continues(previous.as_ref(), reply);
                previous = Some((reply.sender_id.clone(), reply.created_at));
                post_item(reply, first)
            })
            .collect();
        rows.push(Row::Post {
            root: post_item(root, true),
            replies: thread,
        });
    }
    rows
}

/// A message's text in one line. Without a text it is what the message shows instead: the
/// forwarded messages, the files' names or "Picture".
fn in_short(item: &MessageItem) -> String {
    let forwards = || {
        let texts: Vec<&str> = item.forwards.iter().map(|one| one.plain.as_str()).collect();
        format::one_line(&texts.join(" "))
    };
    let files = || {
        let names: Vec<&str> = item.files.iter().map(|file| file.name.as_str()).collect();
        names.join(", ")
    };
    let picture = || {
        if !item.voice_notes.is_empty() {
            gettext("Voice message")
        } else if item.images.is_empty() {
            String::new()
        } else {
            gettext("Picture")
        }
    };
    if item.deleted {
        gettext("This message has been deleted.")
    } else {
        [format::one_line(&item.plain), forwards(), files()]
            .into_iter()
            .find(|text| !text.is_empty())
            .unwrap_or_else(picture)
    }
}

/// The line that stands for a message elsewhere: in its pin bar, among the saved ones.
pub fn excerpt(record: &MessageRecord) -> String {
    let (nobody, clock) = (HashMap::new(), Clock::current());
    in_short(&item(record, &nobody, None, false, today(), clock))
}

/// What a screen reader says for a message's row: who, when, the text and its marks.
fn spoken_message(item: &MessageItem) -> String {
    let message = tr!(
        "{name}, {time}: {text}",
        name = item.sender_name,
        time = item.time,
        text = in_short(item),
    );
    let marks = marks(item).map(|(_, label)| label);
    std::iter::once(message)
        .chain(marks)
        .collect::<Vec<_>>()
        .join(", ")
}

/// The icon and name of each mark on a message.
fn marks(item: &MessageItem) -> impl Iterator<Item = (&'static str, String)> {
    let pinned =
        (item.pinned == Some(true)).then(|| ("view-pin-symbolic", pgettext("message", "Pinned")));
    let saved = item
        .saved
        .then(|| ("user-bookmarks-symbolic", pgettext("message", "Saved")));
    pinned.into_iter().chain(saved)
}

/// The marks on a message, small, at its top.
fn marks_box(item: &MessageItem) -> Option<gtk::Box> {
    let line = gtk::Box::builder()
        .spacing(4)
        .valign(gtk::Align::Start)
        .margin_top(4)
        .build();
    for (icon, label) in marks(item) {
        let icon = gtk::Image::builder()
            .icon_name(icon)
            .pixel_size(12)
            .tooltip_text(&label)
            .css_classes(["dimmed"])
            .build();
        icon.update_property(&[gtk::accessible::Property::Label(&label)]);
        line.append(&icon);
    }
    line.first_child().is_some().then_some(line)
}

/// What a screen reader says for a row of the list.
pub fn spoken(row: &Row) -> String {
    match row {
        Row::Day(label) => label.clone(),
        Row::Event(text) | Row::Recording { text, .. } => text.clone(),
        Row::Message(item) | Row::Post { root: item, .. } => spoken_message(item),
    }
}

/// Where the keyboard focus goes after the list changed.
#[derive(Debug, PartialEq, Eq)]
pub enum FocusAfter {
    /// Its row is still there, and so is it.
    Stays,
    /// Back to what had it before a menu of the row opened: the message box, another message.
    Before,
    /// To the row at this index.
    Row(usize),
    /// No message is left.
    MessageBox,
}

/// Where the focus goes when it was in `shown`, the row at `index` with `below` under it, and the
/// list now holds `rows`. `stayed`: where that row is now, unless it was made again. `before`:
/// what had the focus outside the row's menus is still on screen; when the row itself had it, it
/// went with the row.
pub fn focus_after(
    stayed: Option<usize>,
    before: bool,
    rows: &[Row],
    shown: &Row,
    below: Option<&Row>,
    index: usize,
) -> FocusAfter {
    // The same message, wherever it is now.
    let find = |shown: &Row| {
        rows.iter()
            .position(|row| match (row.message_id(), shown.message_id()) {
                (Some(row), Some(shown)) => row == shown,
                _ => row == shown,
            })
    };
    // Older messages of the same day come in between the day line and the message under it. The
    // view stays at that message, and the focus with it.
    if matches!(shown, Row::Day(_))
        && let Some(line) = stayed.or_else(|| find(shown))
        && let Some(below) = below.and_then(find)
        && below > line + 1
    {
        return FocusAfter::Row(below);
    }
    if stayed.is_some() {
        return FocusAfter::Stays;
    }
    if before {
        return FocusAfter::Before;
    }
    // Else what took its place.
    match find(shown) {
        Some(index) => FocusAfter::Row(index),
        None => rows
            .len()
            .checked_sub(1)
            .map_or(FocusAfter::MessageBox, |last| {
                FocusAfter::Row(index.min(last))
            }),
    }
}

/// A gap appeared in the history, and the messages `behind` it are not shown until older pages
/// reach them: whether all those in view are.
pub fn all_behind_gap<'a>(
    in_view: impl Iterator<Item = &'a Row>,
    behind: &HashSet<String>,
) -> bool {
    let mut messages = in_view.filter_map(Row::message_id).peekable();
    messages.peek().is_some() && messages.all(|id| behind.contains(id))
}

/// The index for `focus_after` when `shown`, the focused row, may have gone behind a gap: the
/// last row when the view goes to the newest messages (`view_gone`), else the oldest message
/// left, under its day line, where the view stays.
pub fn index_at_gap(shown: &Row, index: usize, behind: &HashSet<String>, view_gone: bool) -> usize {
    if view_gone {
        usize::MAX
    } else if shown.message_id().is_some_and(|id| behind.contains(id)) {
        1
    } else {
        index
    }
}

pub fn today() -> NaiveDate {
    Local::now().date_naive()
}

// ---- widgets ----

fn body_label(item: &MessageItem) -> gtk::Label {
    if item.deleted {
        let label = text_label();
        label.set_text(&gettext("This message has been deleted."));
        label.add_css_class("dimmed");
        label.set_selectable(false);
        return label;
    }
    rich_label(&item.markup, &item.plain)
}

fn text_label() -> gtk::Label {
    gtk::Label::builder()
        .wrap(true)
        .wrap_mode(pango::WrapMode::WordChar)
        .xalign(0.0)
        .selectable(true)
        .max_width_chars(80)
        .build()
}

/// Message text as markup, or as plain text when GTK refuses the markup.
fn rich_label(markup: &str, plain: &str) -> gtk::Label {
    let label = text_label();
    if markup::is_valid(markup) {
        label.set_markup(markup);
        // A Teams meeting link joins the meeting here, as Rusty Teams' Join card does, and a
        // Teams message link opens that message; any other link opens only when `open_link`
        // allows it, not by the label's own handler.
        label.connect_activate_link(|label, uri| {
            let action = if crate::calls::meeting::from_link(uri).is_some() {
                Some("win.join-link")
            } else {
                teams_core::parse_message_link(uri).map(|_| "win.message-link")
            };
            if action.is_none_or(|action| {
                label
                    .activate_action(action, Some(&uri.to_variant()))
                    .is_err()
            }) {
                super::files::open_in_browser(label, uri);
            }
            glib::Propagation::Stop
        });
    } else {
        label.set_text(plain);
    }
    label
}

/// Rusty Teams' `forwarded_header`: a small forward arrow and "Forwarded" at the top of the
/// message.
fn forwarded_label() -> gtk::Box {
    let line = gtk::Box::builder()
        .spacing(4)
        .css_classes(["forwarded", "caption", "dimmed"])
        .build();
    line.append(
        &gtk::Image::builder()
            .icon_name("mail-forward-symbolic")
            .pixel_size(12)
            .accessible_role(gtk::AccessibleRole::Presentation)
            .build(),
    );
    line.append(&gtk::Label::new(Some(&forwarded())));
    line
}

/// The forwarded original in a quote frame: its sender and time above its text, as Rusty Teams'
/// forward quote.
fn forward_card(forward: &Forward) -> gtk::Box {
    let card = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(2)
        .css_classes(["forward-card"])
        .build();
    let header = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    if let Some(name) = &forward.sender_name {
        header.append(
            &gtk::Label::builder()
                .label(name)
                .ellipsize(pango::EllipsizeMode::End)
                .xalign(0.0)
                .css_classes(["caption-heading"])
                .build(),
        );
    }
    if let Some(time) = &forward.time {
        header.append(
            &gtk::Label::builder()
                .label(time)
                .css_classes(["caption", "dimmed"])
                .build(),
        );
    }
    if header.first_child().is_some() {
        card.append(&header);
    }
    let text = rich_label(&forward.markup, &forward.plain);
    if forward.state != teams_core::ForwardState::Ready {
        text.add_css_class("dimmed");
        text.set_selectable(false);
    }
    card.append(&text);
    card
}

/// Rusty Teams' `message_row.forwarded`.
pub fn forwarded() -> String {
    gettext("Forwarded")
}

fn reactions_box(item: &MessageItem) -> Option<gtk::Box> {
    if item.reactions.is_empty() || item.deleted {
        return None;
    }
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    for reaction in &item.reactions {
        let pill = gtk::Button::builder()
            .focus_on_click(false)
            .label(format!(
                "{} {}",
                shown_emoji(&reaction.emoji),
                reaction.count
            ))
            .tooltip_text(if reaction.mine {
                gettext("Remove your reaction")
            } else {
                gettext("React")
            })
            .action_name("msg.react")
            .action_target(&(item.id.as_str(), reaction.key.as_str()).to_variant())
            .css_classes(["reaction", "caption-heading"])
            .build();
        if reaction.mine {
            pill.add_css_class("mine");
        }
        row.append(&pill);
    }
    Some(row)
}

/// Between a message and its floating bar.
const BAR_GAP: i32 = 6;

/// Remind Me with Teams' times and Custom…, or Edit Reminder and Remove Reminder.
fn fill_reminder_menu(context: &Ctx, menu: &gio::Menu, message_id: &str) {
    menu.remove_all();
    let times = gio::Menu::new();
    let now = Local::now();
    let add = |label: &str, key: &str| {
        let entry = gio::MenuItem::new(Some(label), None);
        entry
            .set_action_and_target_value(Some("msg.remind"), Some(&(message_id, key).to_variant()));
        times.append_item(&entry);
    };
    for choice in crate::reminders::Choice::ALL {
        add(&choice.label(now, Clock::current()), choice.key());
    }
    add(&gettext("Custom…"), "custom");
    if context.backend.has_reminder(message_id) {
        menu.append_submenu(Some(&gettext("Edit Reminder")), &times);
        let remove = gio::MenuItem::new(Some(&gettext("Remove Reminder")), None);
        remove
            .set_action_and_target_value(Some("msg.remind-remove"), Some(&message_id.to_variant()));
        menu.append_item(&remove);
    } else {
        menu.append_submenu(Some(&gettext("Remind Me")), &times);
    }
}

/// Where a message's bar is: in a chat, in a channel, or none while messages are checked for a
/// forward.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Actions {
    Chat,
    Channel,
    Off,
}

/// Teams' bar on a message: the quick reactions and More options. It shows while the pointer is on
/// the message (`line`) and while the keyboard is in it or on its list row (`row`, none for a
/// post's replies). Right-click, Menu and Shift+F10 open the same menu.
fn action_bar(
    context: &Ctx,
    item: &MessageItem,
    line: &gtk::Overlay,
    row: Option<&gtk::ListBoxRow>,
    actions: Actions,
) -> gtk::Box {
    let bar = gtk::Box::builder()
        .spacing(2)
        .valign(gtk::Align::Start)
        .opacity(0.0)
        .can_target(false)
        .can_focus(false)
        .css_classes(["message-actions"])
        .build();
    if item.deleted || actions == Actions::Off {
        return bar;
    }
    let target = item.id.to_variant();
    for (key, emoji) in quick_reactions() {
        bar.append(
            &gtk::Button::builder()
                .label(shown_emoji(&emoji))
                .focus_on_click(false)
                .tooltip_text(reaction_name(key))
                .action_name("msg.react")
                .action_target(&(item.id.as_str(), key).to_variant())
                .css_classes(["flat", "circular", "quick-reaction"])
                .build(),
        );
    }
    let menu = gio::Menu::new();
    let entry = |label: &str, action: &str| {
        let entry = gio::MenuItem::new(Some(label), None);
        entry.set_action_and_target_value(Some(action), Some(&target));
        entry
    };
    let add = |label: &str, action: &str| menu.append_item(&entry(label, action));
    add(&gettext("Reply"), "msg.reply");
    if item.thread.is_some() {
        add(&gettext("Reply in Thread"), "msg.thread");
    }
    // After Reply, as in Teams and Rusty Teams' message menu; deleted messages have no menu. In
    // a chat it asks whether this message goes or several.
    if context.backend.capabilities().forward {
        if actions == Actions::Chat {
            let forward = gio::Menu::new();
            forward.append_item(&entry(&super::forward::this_message(), "msg.forward"));
            forward.append_item(&entry(&super::forward::multiple_messages(), "msg.select"));
            menu.append_submenu(Some(&super::forward::action()), &forward);
        } else {
            add(&super::forward::action(), "msg.forward");
        }
    }
    add(&gettext("Copy Text"), "msg.copy");
    if context.backend.capabilities().marks {
        if item.saved {
            add(&gettext("Unsave This Message"), "msg.unsave");
        } else {
            add(&gettext("Save This Message"), "msg.save");
        }
        match item.pinned {
            Some(true) => add(&gettext("Unpin"), "msg.unpin"),
            Some(false) => add(&gettext("Pin for Everyone"), "msg.pin"),
            None => {}
        }
    }
    if item.own {
        if item.editable {
            add(&gettext("Edit"), "msg.edit");
        }
        add(&gettext("Delete"), "msg.delete");
    }
    let reminder = gio::Menu::new();
    if context.backend.capabilities().later {
        menu.append_section(None, &reminder);
    }
    // Any emoji as a reaction, as Teams' "More Reactions": Teams' own key for it.
    // Made when first opened: a chooser holds every emoji, too much for each row.
    let emoji = gtk::MenuButton::builder()
        .icon_name("face-smile-symbolic")
        .tooltip_text(gettext("More Reactions"))
        .css_classes(["flat", "circular"])
        .build();
    let message_id = item.id.clone();
    emoji.set_create_popup_func(move |button| {
        if button.popover().is_some() {
            return;
        }
        let chooser = gtk::EmojiChooser::new();
        let message_id = message_id.clone();
        chooser.connect_emoji_picked(move |chooser, glyph| {
            let key = chatsvc::reaction_key(glyph);
            let parameter = (message_id.as_str(), key.as_deref().unwrap_or_default()).to_variant();
            let _ = chooser.activate_action("msg.react", Some(&parameter));
        });
        button.set_popover(Some(&chooser));
    });
    bar.append(&emoji);
    let more = gtk::MenuButton::builder()
        .icon_name("view-more-symbolic")
        .tooltip_text(gettext("More Options"))
        .menu_model(&menu)
        .css_classes(["flat", "circular"])
        .build();
    if context.backend.capabilities().later {
        // Read when it opens: its times count from then, and the message may have a reminder.
        let (context, id) = (context.clone(), item.id.clone());
        more.set_create_popup_func(move |_| fill_reminder_menu(&context, &reminder, &id));
    }
    bar.append(&more);

    // A click on the bar leaves the focus where it was (the message box): when the bar hides,
    // a focused button in it would make GTK pass the focus to another message, and the view
    // would scroll there. A menu button's click lands on the toggle inside it.
    for button in [&emoji, &more] {
        button.set_focus_on_click(false);
        if let Some(toggle) = button.first_child() {
            toggle.set_focus_on_click(false);
        }
    }
    show_while_used(&bar, line, row, [&emoji, &more]);

    let click = gtk::GestureClick::builder().button(3).build();
    click.connect_pressed(glib::clone!(
        #[weak]
        bar,
        #[weak]
        more,
        move |gesture, _, _, _| {
            gesture.set_state(gtk::EventSequenceState::Claimed);
            show_bar(&bar, true);
            more.popup();
        }
    ));
    line.add_controller(click);
    // After the text's own menu (its selection, a link's address), as with a right-click on it.
    // On the list row only when the row itself has the focus: a post's row also holds its replies.
    menu_keys(line, gtk::PropagationPhase::Bubble, &bar, [&emoji, &more]);
    if let Some(row) = row {
        menu_keys(row, gtk::PropagationPhase::Target, &bar, [&emoji, &more]);
    }
    bar
}

/// Menu and Shift+F10 on `widget` open the message's menu, the last of `buttons`; not while one
/// of the bar's menus is open, which the keys belong to then.
fn menu_keys(
    widget: &impl IsA<gtk::Widget>,
    phase: gtk::PropagationPhase,
    bar: &gtk::Box,
    buttons: [&gtk::MenuButton; 2],
) {
    let keys = gtk::ShortcutController::new();
    keys.set_propagation_phase(phase);
    let [emoji, more] = buttons;
    let open = gtk::CallbackAction::new(glib::clone!(
        #[weak]
        bar,
        #[weak]
        emoji,
        #[weak]
        more,
        #[upgrade_or]
        glib::Propagation::Proceed,
        move |_, _| {
            if emoji.is_active() || more.is_active() {
                return glib::Propagation::Proceed;
            }
            show_bar(&bar, true);
            more.popup();
            glib::Propagation::Stop
        }
    ));
    keys.add_shortcut(gtk::Shortcut::new(
        gtk::ShortcutTrigger::parse_string("Menu|<Shift>F10"),
        Some(open),
    ));
    widget.add_controller(keys);
}

fn show_bar(bar: &gtk::Box, on: bool) {
    bar.set_opacity(if on { 1.0 } else { 0.0 });
    bar.set_can_target(on);
    if !on
        && let Some(root) = bar.root()
        && root.focus().is_some_and(|focus| focus.is_ancestor(bar))
    {
        root.set_focus(None::<&gtk::Widget>);
    }
    // Hidden buttons must not take the keyboard focus and react unseen.
    bar.set_can_focus(on);
}

/// Whether the keyboard focus is on the message: on its list row, or in its line. The menus of
/// the bar are in the line.
fn has_focus(line: &gtk::Overlay, row: Option<&gtk::ListBoxRow>) -> bool {
    line.root()
        .and_then(|root| root.focus())
        .is_some_and(|focus| focus.is_ancestor(line) || row.is_some_and(|row| focus == *row))
}

/// Whether the keyboard brought the focus here: not a click into the text, which would leave the
/// bar on a message the pointer has long left, and not a menu the pointer opened.
fn focused_by_keyboard(line: &gtk::Overlay) -> bool {
    line.root().is_some_and(|root| {
        root.downcast_ref::<gtk::Window>()
            .is_some_and(|window| window.gets_focus_visible())
            && root
                .focus()
                .is_some_and(|focus| focus.ancestor(gtk::Popover::static_type()).is_none())
    })
}

/// Shows the bar while the pointer or the keyboard is on its message, or a menu of `buttons` is
/// open.
fn show_while_used(
    bar: &gtk::Box,
    line: &gtk::Overlay,
    row: Option<&gtk::ListBoxRow>,
    buttons: [&gtk::MenuButton; 2],
) {
    let hovered = Rc::new(Cell::new(false));
    let focused = Rc::new(Cell::new(false));
    let [emoji, more] = buttons;
    let update = Rc::new(glib::clone!(
        #[weak]
        bar,
        #[weak]
        emoji,
        #[weak]
        more,
        #[strong]
        hovered,
        #[strong]
        focused,
        move || show_bar(
            &bar,
            hovered.get() || focused.get() || emoji.is_active() || more.is_active()
        )
    ));

    let motion = gtk::EventControllerMotion::new();
    // Not on entering: after a menu of the bar closed, GTK still has the pointer inside and
    // tells of no second entry. But not when GTK does not have it inside: after a row was made
    // again under the pointer it moves here untold, and its leaving would not be told either.
    motion.connect_motion(glib::clone!(
        #[strong]
        hovered,
        #[strong]
        update,
        move |motion, _, _| {
            if motion.contains_pointer() && !hovered.replace(true) {
                update();
            }
        }
    ));
    motion.connect_leave(glib::clone!(
        #[strong]
        hovered,
        #[strong]
        update,
        move |_| {
            hovered.set(false);
            update();
        }
    ));
    line.add_controller(motion);

    // Whether the keyboard is on the message now. While a menu opens the focus is nowhere for a
    // moment, and then in the menu: that changes nothing.
    let follow = Rc::new(glib::clone!(
        #[weak]
        line,
        #[weak]
        emoji,
        #[weak]
        more,
        #[strong(rename_to = row)]
        row.map(|row| row.downgrade()),
        #[strong]
        focused,
        #[strong]
        update,
        move || {
            if emoji.is_active() || more.is_active() {
                return;
            }
            let row = row.as_ref().and_then(glib::WeakRef::upgrade);
            if !has_focus(&line, row.as_ref()) {
                focused.set(false);
            } else if !focused.get() {
                focused.set(focused_by_keyboard(&line));
            }
            update();
        }
    ));
    // At once, so the next Tab finds the bar's buttons, and again when GTK is done moving the
    // focus: on its way from the row into the bar it is nowhere.
    let moved = {
        let follow = follow.clone();
        move |here: bool| {
            if here {
                follow();
            }
            let follow = follow.clone();
            glib::idle_add_local_once(move || follow());
        }
    };
    let inside = gtk::EventControllerFocus::new();
    inside.connect_contains_focus_notify(glib::clone!(
        #[strong]
        moved,
        move |inside| moved(inside.contains_focus())
    ));
    line.add_controller(inside);
    if let Some(row) = row {
        let on_row = gtk::EventControllerFocus::new();
        on_row.connect_is_focus_notify(move |on_row| moved(on_row.is_focus()));
        row.add_controller(on_row);
    }

    // Where the keyboard focus was when the pointer was last pressed on the message.
    let before: Rc<RefCell<Option<glib::WeakRef<gtk::Widget>>>> = Rc::default();
    let press = gtk::GestureClick::builder()
        .button(0)
        .propagation_phase(gtk::PropagationPhase::Capture)
        .build();
    press.connect_pressed(glib::clone!(
        #[strong]
        before,
        move |press, _, _, _| {
            let focus = press.widget().and_then(|line| line.root()?.focus());
            *before.borrow_mut() = focus.map(|focus| focus.downgrade());
        }
    ));
    line.add_controller(press);
    for button in buttons {
        button.connect_active_notify(glib::clone!(
            #[weak]
            line,
            #[strong]
            hovered,
            #[strong]
            focused,
            #[strong]
            update,
            #[strong]
            follow,
            #[strong]
            before,
            move |button| {
                if button.is_active() {
                    return;
                }
                // The pointer was on the menu: it is on the message again once it moves there.
                hovered.set(false);
                update();
                // Opened with the pointer: the focus goes back to the message box, not to this
                // row, unless what was picked took it out of the messages. The row may be gone by
                // then: a reaction or Delete makes it again.
                let before = before
                    .take()
                    .and_then(|before| before.upgrade())
                    .filter(|_| !focused.get());
                let follow = follow.clone();
                let list = line.ancestor(gtk::ListBox::static_type());
                glib::idle_add_local_once(move || {
                    if let (Some(before), Some(list)) = (before, list) {
                        let left_here = before.root().is_some_and(|root| {
                            root.focus().is_none_or(|focus| {
                                focus.is_ancestor(&list) || list.is_ancestor(&focus)
                            })
                        });
                        if left_here {
                            before.grab_focus();
                        }
                    }
                    follow();
                });
            }
        ));
    }
}

/// Your deleted message: "This message has been deleted." and Undo, as in Teams.
fn deleted_line(item: &MessageItem) -> gtk::Box {
    let line = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    line.append(&body_label(item));
    if item.own {
        line.append(
            &gtk::Button::builder()
                .label(gettext("Undo"))
                .focus_on_click(false)
                .valign(gtk::Align::Center)
                .action_name("msg.undo-delete")
                .action_target(&item.id.to_variant())
                .css_classes(["link-button", "undo-delete"])
                .build(),
        );
    }
    line
}

fn header(item: &MessageItem, show_name: bool) -> gtk::Box {
    let header = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    if show_name {
        let name = gtk::Label::builder()
            .label(&item.sender_name)
            .css_classes(["heading"])
            .ellipsize(pango::EllipsizeMode::End)
            .xalign(0.0)
            .build();
        header.append(&name);
    }
    let time = gtk::Label::builder()
        .label(&item.time)
        .css_classes(["caption", "dimmed"])
        .build();
    header.append(&time);
    if item.edited {
        let edited = gtk::Label::builder()
            .label(gettext("Edited"))
            .css_classes(["caption", "dimmed"])
            .build();
        header.append(&edited);
    }
    match item.importance {
        MessageImportance::Urgent => header.append(&importance_label(&gettext("URGENT!"), "error")),
        MessageImportance::High => {
            header.append(&importance_label(&gettext("IMPORTANT!"), "error"))
        }
        MessageImportance::Normal => {}
    }
    header
}

fn importance_label(text: &str, class: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .css_classes(["caption-heading", class])
        .build()
}

/// The pictures and file cards of a message, below its text.
fn attachments(context: &Ctx, item: &MessageItem) -> Option<gtk::Box> {
    if item.files.is_empty() && item.images.is_empty() && item.voice_notes.is_empty() {
        return None;
    }
    let column = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(6)
        .build();
    for image in &item.images {
        column.append(&super::files::image_widget(context, image));
    }
    for note in &item.voice_notes {
        column.append(&super::voice::player(context, note));
    }
    for card in &item.files {
        column.append(&super::files::file_card(context, card));
    }
    Some(column)
}

/// Text only when there is some: a message of just a picture, a file or a forward shows no empty
/// line.
fn has_text(item: &MessageItem) -> bool {
    item.deleted
        || !item.markup.is_empty()
        || (item.files.is_empty()
            && item.images.is_empty()
            && item.voice_notes.is_empty()
            && item.forwards.is_empty())
}

/// What a message shows from its subject to its files: the forwarded label, the text (the
/// forwarder's comment on a forward) and the forwarded originals.
fn append_body(content: &gtk::Box, item: &MessageItem) {
    if let Some(subject) = &item.subject {
        content.append(
            &gtk::Label::builder()
                .label(subject)
                .css_classes(["title-4"])
                .wrap(true)
                .xalign(0.0)
                .build(),
        );
    }
    if item.deleted {
        content.append(&deleted_line(item));
        return;
    }
    if item.forwarded {
        content.append(&forwarded_label());
    }
    if has_text(item) {
        content.append(&body_label(item));
    }
    for forward in &item.forwards {
        content.append(&forward_card(forward));
    }
}

fn bubble(context: &Ctx, item: &MessageItem) -> gtk::Box {
    let bubble = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(4)
        .css_classes(["bubble"])
        .build();
    if item.own {
        bubble.add_css_class("own");
    }
    match item.importance {
        MessageImportance::Urgent => bubble.add_css_class("urgent"),
        MessageImportance::High => bubble.add_css_class("important"),
        MessageImportance::Normal => {}
    }
    append_body(&bubble, item);
    if let Some(attachments) = attachments(context, item) {
        bubble.append(&attachments);
    }
    if !item.first {
        bubble.set_tooltip_text(Some(&item.time));
    }
    bubble
}

/// A chat message in the list row `list_row`: others on the left with avatar and name, own
/// messages on the right. No bar or menu while `selecting` messages to forward.
pub fn message_widget(
    context: &Ctx,
    item: &MessageItem,
    list_row: &gtk::ListBoxRow,
    selecting: bool,
) -> gtk::Widget {
    let row = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(12)
        .margin_top(if item.first { 12 } else { 2 })
        .build();
    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(3)
        .build();
    // The bar floats instead of taking room: beside the message where there is space, over its
    // top corner where there is not, so a narrow list (the chat beside a call) keeps its width.
    let line = gtk::Overlay::builder().child(&row).build();
    let actions = if selecting {
        Actions::Off
    } else {
        Actions::Chat
    };
    let bar = action_bar(context, item, &line, Some(list_row), actions);
    line.add_overlay(&bar);
    let (placed_row, own) = (row.downgrade(), item.own);
    line.connect_get_child_position(move |line, bar| {
        let row = placed_row.upgrade()?;
        let (_, natural) = bar.preferred_size();
        let (width, room) = (natural.width(), line.width());
        // After the message on its reading side: right of others' messages left to right, and
        // mirrored right to left (where the rows' alignment mirrors too).
        let after = own == (line.direction() == gtk::TextDirection::Rtl);
        let x = if after {
            (row.width() + BAR_GAP).min(room - width)
        } else {
            room - row.width() - width - BAR_GAP
        };
        Some(gtk::gdk::Rectangle::new(
            x.max(0),
            row.margin_top(),
            width,
            natural.height(),
        ))
    });
    if item.own {
        row.set_halign(gtk::Align::End);
        content.set_halign(gtk::Align::End);
        if item.first {
            let header = header(item, false);
            header.set_halign(gtk::Align::End);
            content.append(&header);
        }
    } else {
        row.set_halign(gtk::Align::Start);
        if item.first {
            let avatar = context.avatar(item.sender_id.as_deref(), &item.sender_name, 32);
            avatar.set_valign(gtk::Align::Start);
            row.append(&avatar);
            content.append(&header(item, true));
        } else {
            row.append(&gtk::Box::builder().width_request(32).build());
        }
    }
    let bubble = bubble(context, item);
    if item.own {
        bubble.set_halign(gtk::Align::End);
    } else {
        bubble.set_halign(gtk::Align::Start);
    }
    let marks = marks_box(item);
    if item.receipt.is_none() && marks.is_none() {
        content.append(&bubble);
    } else {
        let beside = gtk::Box::builder()
            .spacing(4)
            .halign(bubble.halign())
            .build();
        beside.append(&bubble);
        // On the bubble's inner side.
        match &marks {
            Some(marks) if item.own => beside.prepend(marks),
            Some(marks) => beside.append(marks),
            None => {}
        }
        // At the bubble's foot, as Rusty Teams' check by the time of your message.
        if let Some(receipt) = &item.receipt {
            beside.append(&receipt_icon(receipt));
        }
        content.append(&beside);
    }
    if let Some(reactions) = reactions_box(item) {
        reactions.set_halign(if item.own {
            gtk::Align::End
        } else {
            gtk::Align::Start
        });
        content.append(&reactions);
    }
    if let Some(thread) = thread_button(item) {
        thread.set_halign(if item.own {
            gtk::Align::End
        } else {
            gtk::Align::Start
        });
        content.append(&thread);
    }
    row.append(&content);
    line.upcast()
}

/// A small check for Sent, an eye for Seen, with Rusty Teams' words as its tooltip and for
/// screen readers.
fn receipt_icon(receipt: &Receipt) -> gtk::Widget {
    let icon = gtk::Image::builder()
        .icon_name(if receipt.seen {
            "view-reveal-symbolic"
        } else {
            "object-select-symbolic"
        })
        .pixel_size(12)
        .valign(gtk::Align::End)
        .margin_bottom(4)
        .tooltip_text(&receipt.label)
        .css_classes(["receipt"])
        .build();
    icon.add_css_class(if receipt.seen { "seen" } else { "dimmed" });
    icon.update_property(&[gtk::accessible::Property::Label(&receipt.label)]);
    icon.upcast()
}

/// Holds a post or a reply and its bar: Tab goes to the text first, then to the bar. GTK takes
/// the stops by their height on screen, so the bar at the top corner would come before the text;
/// a reply shows its bar only once the keyboard is in it, and Tab had passed it by then.
mod post_line {
    use adw::subclass::prelude::*;
    use gtk::glib;
    use gtk::prelude::*;

    #[derive(Default)]
    pub struct PostLine;

    #[glib::object_subclass]
    impl ObjectSubclass for PostLine {
        const NAME: &'static str = "ConfluxPostLine";
        type Type = super::PostLine;
        type ParentType = adw::Bin;
    }

    impl ObjectImpl for PostLine {}

    impl WidgetImpl for PostLine {
        fn focus(&self, direction: gtk::DirectionType) -> bool {
            let line = self.obj().first_child().and_downcast::<gtk::Overlay>();
            let stops = line.as_ref().and_then(|line| {
                let (text, bar) = (line.child()?, line.last_child()?);
                match direction {
                    gtk::DirectionType::TabForward => Some([text, bar]),
                    gtk::DirectionType::TabBackward => Some([bar, text]),
                    _ => None,
                }
            });
            let Some(stops) = stops else {
                return self.parent_focus(direction);
            };
            let from = line
                .and_then(|line| line.focus_child())
                .and_then(|focused| stops.iter().position(|stop| *stop == focused))
                .unwrap_or(0);
            stops[from..].iter().any(|stop| stop.child_focus(direction))
        }
    }

    impl BinImpl for PostLine {}
}

glib::wrapper! {
    pub struct PostLine(ObjectSubclass<post_line::PostLine>)
        @extends adw::Bin, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

fn post_message(
    context: &Ctx,
    item: &MessageItem,
    list_row: Option<&gtk::ListBoxRow>,
    avatar_size: i32,
) -> PostLine {
    let row = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(12)
        .margin_top(if item.first { 8 } else { 0 })
        .build();
    if item.first {
        let avatar = context.avatar(item.sender_id.as_deref(), &item.sender_name, avatar_size);
        avatar.set_valign(gtk::Align::Start);
        row.append(&avatar);
    } else {
        row.append(&gtk::Box::builder().width_request(avatar_size).build());
    }
    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(3)
        .hexpand(true)
        .build();
    if item.first {
        content.append(&header(item, true));
    }
    append_body(&content, item);
    if let Some(attachments) = attachments(context, item) {
        content.append(&attachments);
    }
    if let Some(reactions) = reactions_box(item) {
        content.append(&reactions);
    }
    row.append(&content);
    if let Some(marks) = marks_box(item) {
        row.append(&marks);
    }
    // The bar floats over the top corner instead of taking room, as on chat messages, so a
    // narrow list (a channel meeting's thread beside the call) keeps its width.
    let line = gtk::Overlay::builder().child(&row).build();
    let bar = action_bar(context, item, &line, list_row, Actions::Channel);
    bar.set_halign(gtk::Align::End);
    line.add_overlay(&bar);
    glib::Object::builder().property("child", &line).build()
}

/// A channel post card in the list row `list_row`. `on_reply` gets the post id and author for
/// the composer.
pub fn post_widget(
    context: &Ctx,
    root: &MessageItem,
    replies: &[MessageItem],
    list_row: &gtk::ListBoxRow,
    on_reply: impl Fn(String, String) + 'static,
) -> gtk::Widget {
    let card = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(6)
        .margin_top(6)
        .margin_bottom(4)
        .css_classes(["card", "post"])
        .build();
    if root.importance != MessageImportance::Normal {
        card.add_css_class(if root.importance == MessageImportance::Urgent {
            "urgent"
        } else {
            "important"
        });
    }
    card.append(&post_message(context, root, Some(list_row), 36));
    if !replies.is_empty() {
        let thread = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(4)
            // Under the post's text: its avatar (36) and the gap (12).
            .margin_start(48)
            .css_classes(["replies"])
            .build();
        for reply in replies {
            thread.append(&post_message(context, reply, None, 24));
        }
        card.append(&thread);
    }
    let reply = gtk::Button::builder()
        .label(gettext("Reply"))
        .halign(gtk::Align::Start)
        // Its label (after the button's 8 px padding) lines up with the post's text.
        .margin_start(40)
        .css_classes(["flat", "reply-button", "caption-heading"])
        .build();
    let (id, name) = (root.id.clone(), root.sender_name.clone());
    reply.connect_clicked(move |_| on_reply(id.clone(), name.clone()));
    card.append(&reply);
    card.upcast()
}

pub fn day_widget(label: &str) -> gtk::Widget {
    gtk::Label::builder()
        .label(label)
        .css_classes(["day-separator", "caption-heading", "dimmed"])
        .halign(gtk::Align::Center)
        .build()
        .upcast()
}

pub fn event_widget(text: &str) -> gtk::Widget {
    gtk::Label::builder()
        .label(text)
        .wrap(true)
        .justify(gtk::Justification::Center)
        .css_classes(["event", "caption", "dimmed"])
        .halign(gtk::Align::Center)
        .build()
        .upcast()
}

/// A saved recording's line with Rusty Teams' View recap: the main window opens the Recap at
/// that recording (`win.recap-recording`); where it cannot (the chat beside a call), the
/// recording opens in the browser, as Rusty Teams does when its Recap does not list it.
pub fn recording_widget(text: &str, message_id: &str, url: Option<&str>) -> gtk::Widget {
    let line = adw::WrapBox::builder()
        .child_spacing(6)
        .align(0.5)
        .halign(gtk::Align::Center)
        .css_classes(["event"])
        .build();
    line.append(
        &gtk::Label::builder()
            .label(text)
            .css_classes(["caption", "dimmed"])
            .build(),
    );
    let view = gtk::Button::builder()
        .label(crate::recap::view_recap())
        .valign(gtk::Align::Center)
        .css_classes(["link", "caption"])
        .build();
    let (message_id, url) = (message_id.to_owned(), url.map(str::to_owned));
    view.connect_clicked(move |button| {
        let target = (message_id.clone(), url.clone().unwrap_or_default()).to_variant();
        if button
            .activate_action("win.recap-recording", Some(&target))
            .is_err()
            && let Some(url) = &url
        {
            super::files::open_in_browser(button, url);
        }
    });
    line.append(&view);
    line.upcast()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration, TimeZone};

    /// The names are for the screen: Teams gets the ids (`calling::Reaction::name`).
    #[test]
    fn every_offered_reaction_has_a_name() {
        let quick = quick_reactions().map(|(key, _)| reaction_name(key));
        assert_eq!(
            quick.collect::<Vec<_>>(),
            ["Like", "Heart", "Laugh", "Surprised"]
        );
        let call = calling::Reaction::ALL.map(|reaction| reaction_name(reaction.name()));
        assert_eq!(call, ["Like", "Heart", "Applause", "Laugh", "Surprised"]);
    }

    #[test]
    fn forward_notes_are_teams_cores_texts() {
        assert_eq!(forward_loading_text(), teams_core::FORWARD_LOADING_TEXT);
        assert_eq!(
            forward_unavailable_text(),
            teams_core::FORWARD_UNAVAILABLE_TEXT
        );
    }

    fn record(id: &str, sender: &str, at: DateTime<Utc>, reply_to: Option<&str>) -> MessageRecord {
        MessageRecord {
            conversation_id: "c".into(),
            message_id: id.into(),
            reply_to_id: reply_to.map(str::to_owned),
            sender_id: Some(sender.into()),
            sender_name: Some(sender.to_uppercase()),
            created_at: at,
            body_html: format!("<p>{id}</p>"),
            attachments_json: "[]".into(),
            reactions_json: "[]".into(),
            mentions_json: "[]".into(),
            links_json: "[]".into(),
            ..MessageRecord::default()
        }
    }

    fn noon() -> DateTime<Utc> {
        Local
            .with_ymd_and_hms(2026, 12, 14, 12, 0, 0)
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn same_sender_within_the_gap_shares_a_header() {
        let start = noon();
        let records = vec![
            record("1", "ann", start, None),
            record("2", "ann", start + Duration::minutes(2), None),
            record("3", "ann", start + Duration::minutes(30), None),
            record("4", "bob", start + Duration::minutes(31), None),
        ];
        let rows = chat_rows(
            &records,
            Some("ann"),
            format::local_day(start),
            Clock::Hours24,
        );
        let firsts: Vec<(String, bool, bool)> = rows
            .iter()
            .filter_map(|row| match row {
                Row::Message(item) => Some((item.id.clone(), item.first, item.own)),
                _ => None,
            })
            .collect();
        assert_eq!(
            firsts,
            vec![
                ("1".into(), true, true),
                ("2".into(), false, true),
                ("3".into(), true, true),
                ("4".into(), true, false),
            ]
        );
        assert_eq!(rows[0], Row::Day("Today".into()));
    }

    #[test]
    fn a_saved_recording_line_keeps_its_message_and_link() {
        let start = noon();
        let event = |phase, recording| teams_core::CallEvent {
            phase,
            call_type: teams_core::CallType::Meeting,
            call_id: "call".into(),
            duration_seconds: None,
            initiator_id: None,
            initiator_name: None,
            participant_ids: Vec::new(),
            participant_names: Vec::new(),
            recording,
            huddle: false,
        };
        let recording = teams_core::Recording {
            name: Some("Sync-Meeting Recording.mp4".into()),
            url: Some("https://a.example/sync.mp4".into()),
            organizer_id: None,
        };
        let mut started = record("1", "ann", start, None);
        started.call_event_json = Some(event(teams_core::CallPhase::Started, None).to_json());
        let mut saved = record("2", "ann", start + Duration::minutes(5), None);
        saved.call_event_json =
            Some(event(teams_core::CallPhase::RecordingSaved, Some(recording)).to_json());
        let rows = chat_rows(
            &[started, saved],
            None,
            format::local_day(start),
            Clock::Hours24,
        );
        assert_eq!(
            rows[1..],
            [
                Row::Event("Meeting started".into()),
                Row::Recording {
                    text: "Recording is ready".into(),
                    message_id: "2".into(),
                    url: Some("https://a.example/sync.mp4".into()),
                },
            ]
        );
    }

    #[test]
    fn a_row_says_who_when_and_what() {
        let start = noon();
        let mut gone = record("2", "bob", start, None);
        gone.deleted = true;
        let rows = chat_rows(
            &[record("1", "ann", start, None), gone],
            None,
            format::local_day(start),
            Clock::Hours24,
        );
        let time = format::time(start, Clock::Hours24);
        assert_eq!(
            rows.iter().map(spoken).collect::<Vec<_>>(),
            [
                "Today".to_owned(),
                format!("ANN, {time}: 1"),
                format!("BOB, {time}: This message has been deleted."),
            ]
        );
    }

    #[test]
    fn marks_go_on_posts_and_replies_but_not_on_deleted_messages() {
        let mut deleted = record("3", "ann", noon(), None);
        deleted.deleted = true;
        let records = [
            record("1", "ann", noon(), None),
            record("2", "bob", noon(), Some("1")),
            deleted,
        ];
        let order = ChannelPostOrder::OldestFirst;
        let mut rows = channel_rows(&records, None, today(), order, Clock::Hours24);
        add_marks(&mut rows, |id| (true, (id != "2").then_some(true)));
        let of = |item: &MessageItem| (item.id.clone(), item.saved, item.pinned);
        let marked: Vec<_> = rows
            .iter()
            .filter_map(|row| match row {
                Row::Post { root, replies } => Some(std::iter::once(root).chain(replies).map(of)),
                _ => None,
            })
            .flatten()
            .collect();
        let expected = [
            ("1".to_owned(), true, Some(true)),
            ("2".to_owned(), true, None),
            ("3".to_owned(), false, None),
        ];
        assert_eq!(marked, expected);
        let post = rows.iter().find(|row| matches!(row, Row::Post { .. }));
        assert!(spoken(post.unwrap()).ends_with(", Pinned, Saved"));
    }

    #[test]
    fn a_new_day_starts_a_new_group() {
        let start = noon();
        let records = vec![
            record("1", "ann", start - Duration::days(1), None),
            record("2", "ann", start, None),
        ];
        let rows = chat_rows(&records, None, format::local_day(start), Clock::Hours24);
        assert!(matches!(&rows[0], Row::Day(label) if label == "Yesterday"));
        assert!(matches!(&rows[2], Row::Day(label) if label == "Today"));
        assert!(matches!(&rows[3], Row::Message(item) if item.first));
    }

    /// Four messages of one day; the rows are the day and the messages "1" to "4".
    fn four_rows() -> Vec<Row> {
        let start = noon();
        let records: Vec<MessageRecord> = (1..=4)
            .map(|n| record(&n.to_string(), "ann", start + Duration::minutes(n), None))
            .collect();
        chat_rows(&records, None, format::local_day(start), Clock::Hours24)
    }

    #[test]
    fn a_message_made_again_keeps_the_keyboard_focus() {
        let rows = four_rows();
        // Its receipt, a reaction or its text changed: it is found by its message.
        let mut changed = rows.clone();
        let Row::Message(item) = &mut changed[3] else {
            panic!("a message");
        };
        item.plain = "edited".into();
        assert_eq!(
            focus_after(None, false, &changed, &rows[3], None, 3),
            FocusAfter::Row(3)
        );
        // Older messages came in above it at the same time: it is further down, and never the
        // first row, where the view would jump to the top of the history.
        let mut older = vec![
            Row::Event("Ann joined".into()),
            Row::Event("Bob left".into()),
        ];
        older.extend(changed);
        assert_eq!(
            focus_after(None, false, &older, &rows[3], None, 3),
            FocusAfter::Row(5)
        );
    }

    #[test]
    fn a_row_that_stayed_keeps_its_focus_and_menu() {
        let rows = four_rows();
        for before in [true, false] {
            assert_eq!(
                focus_after(Some(2), before, &rows, &rows[2], None, 2),
                FocusAfter::Stays
            );
        }
    }

    #[test]
    fn older_messages_of_the_day_take_the_focus_off_its_line() {
        let rows = four_rows();
        let below = Some(&rows[1]);
        // Two came in under the day line, which stayed where it is: the view stays at the message
        // that was under it, also when that one was made again.
        let mut older = rows.clone();
        older.splice(1..1, [Row::Event("a".into()), Row::Event("b".into())]);
        let Row::Message(item) = &mut older[3] else {
            panic!("a message");
        };
        item.first = !item.first;
        assert_eq!(
            focus_after(Some(0), true, &older, &rows[0], below, 0),
            FocusAfter::Row(3)
        );
        // The same with older days above them: the line was made again further down.
        let mut both = older.clone();
        both.splice(0..0, [Row::Day("Monday".into()), Row::Event("c".into())]);
        assert_eq!(
            focus_after(None, false, &both, &rows[0], below, 0),
            FocusAfter::Row(5)
        );
        // Only older days came in above: the line moved along with the view.
        let mut days = rows.clone();
        days.splice(0..0, [Row::Day("Monday".into()), Row::Event("a".into())]);
        assert_eq!(
            focus_after(Some(2), true, &days, &rows[0], below, 0),
            FocusAfter::Stays
        );
        // Something else changed.
        assert_eq!(
            focus_after(Some(0), true, &rows, &rows[0], below, 0),
            FocusAfter::Stays
        );
    }

    #[test]
    fn a_menu_opened_with_the_pointer_gives_the_focus_back_to_the_box() {
        let rows = four_rows();
        assert_eq!(
            focus_after(None, true, &rows, &rows[4], None, 4),
            FocusAfter::Before
        );
    }

    #[test]
    fn a_message_that_went_passes_the_focus_to_the_one_in_its_place() {
        let rows = four_rows();
        let without = |gone: usize| {
            let mut left = rows.clone();
            left.remove(gone);
            left
        };
        assert_eq!(
            focus_after(None, false, &without(2), &rows[2], None, 2),
            FocusAfter::Row(2)
        );
        // The newest went: the last one left.
        assert_eq!(
            focus_after(None, false, &without(4), &rows[4], None, 4),
            FocusAfter::Row(3)
        );
        assert_eq!(
            focus_after(None, false, &[], &rows[4], None, 4),
            FocusAfter::MessageBox
        );
        // A day has no message: it is found by its name, not taken for another day.
        assert_eq!(
            focus_after(None, false, &rows, &Row::Day("Today".into()), None, 3),
            FocusAfter::Row(0)
        );
    }

    #[test]
    fn a_gap_takes_the_reader_to_the_newest_messages() {
        let rows = four_rows();
        let behind = |ids: &[&str]| ids.iter().map(|id| id.to_string()).collect();
        // The first two went, and with them all that was in view: to the last row.
        let gone: HashSet<String> = behind(&["1", "2"]);
        let left = [&rows[..1], &rows[3..]].concat();
        assert!(all_behind_gap(rows[..3].iter(), &gone));
        let index = index_at_gap(&rows[1], 1, &gone, true);
        assert_eq!(
            focus_after(None, false, &left, &rows[1], None, index),
            FocusAfter::Row(2)
        );
        // Also from the day line, which is another one then.
        let index = index_at_gap(&rows[0], 0, &gone, true);
        let other_day = [vec![Row::Day("Friday".into())], left[1..].to_vec()].concat();
        assert_eq!(
            focus_after(None, false, &other_day, &rows[0], None, index),
            FocusAfter::Row(2)
        );
        // One in view is left: the view stays there, and the focus goes to the oldest left.
        assert!(!all_behind_gap(rows[..4].iter(), &gone));
        let index = index_at_gap(&rows[2], 2, &gone, false);
        assert_eq!(
            focus_after(None, false, &left, &rows[2], None, index),
            FocusAfter::Row(1)
        );
        // A focused message that is still listed is found by itself.
        let index = index_at_gap(&rows[4], 4, &gone, false);
        assert_eq!(
            focus_after(None, false, &left, &rows[4], None, index),
            FocusAfter::Row(2)
        );
        // The gap was there before, or no message is in view: nothing to do.
        assert!(!all_behind_gap(rows[3..].iter(), &gone));
        assert!(!all_behind_gap(rows[..1].iter(), &gone));
    }

    #[test]
    fn a_message_without_text_is_spoken_by_what_it_shows() {
        let Row::Message(message) = four_rows().remove(1) else {
            panic!("a message");
        };
        let after_name = |item: &MessageItem| {
            let spoken = spoken(&Row::Message(item.clone()));
            spoken.strip_prefix("ANN, 12:01: ").map(str::to_owned)
        };
        assert_eq!(after_name(&message).as_deref(), Some("1"));
        let empty = MessageItem {
            plain: String::new(),
            ..message
        };
        let picture = teams_core::ImageRef {
            id: "p".into(),
            url: "https://example.org/p.png".into(),
            width: None,
            height: None,
            alt: None,
        };
        let pictures = MessageItem {
            images: vec![picture],
            ..empty.clone()
        };
        assert_eq!(after_name(&pictures).as_deref(), Some("Picture"));
        let file = |name: &str| teams_core::FileCard {
            name: name.into(),
            kind: teams_core::FileKind::Image,
            content_type: None,
            size: None,
            open_url: String::new(),
        };
        let files = MessageItem {
            files: vec![file("a.png"), file("b.png")],
            ..pictures
        };
        assert_eq!(after_name(&files).as_deref(), Some("a.png, b.png"));
        // A forward without a comment: the forwarded text.
        let forward = MessageItem {
            forwards: vec![Forward {
                sender_id: None,
                sender_name: None,
                time: None,
                markup: String::new(),
                plain: "original\nwords".into(),
                state: teams_core::ForwardState::Ready,
            }],
            ..files
        };
        assert_eq!(after_name(&forward).as_deref(), Some("original words"));
    }

    #[test]
    fn channel_replies_sit_under_their_post() {
        let start = noon();
        let records = vec![
            record("p1", "ann", start, None),
            record("p2", "bob", start + Duration::minutes(1), None),
            record("r1", "bob", start + Duration::minutes(2), Some("p1")),
            record(
                "r2",
                "cat",
                start + Duration::minutes(3),
                Some("missing-root"),
            ),
        ];
        let rows = channel_rows(
            &records,
            None,
            format::local_day(start),
            ChannelPostOrder::OldestFirst,
            Clock::Hours24,
        );
        let posts: Vec<(String, Vec<String>)> = rows
            .iter()
            .filter_map(|row| match row {
                Row::Post { root, replies } => Some((
                    root.id.clone(),
                    replies.iter().map(|reply| reply.id.clone()).collect(),
                )),
                _ => None,
            })
            .collect();
        assert_eq!(
            posts,
            vec![
                ("p2".into(), vec![]),
                ("p1".into(), vec!["r1".into()]),
                ("r2".into(), vec![]),
            ]
        );
    }

    #[test]
    fn channel_posts_follow_their_newest_activity_in_the_chosen_order() {
        let start = noon();
        let records = vec![
            record("p1", "ann", start, None),
            record("p2", "bob", start + Duration::minutes(1), None),
            record("p3", "cat", start + Duration::minutes(2), None),
            record("r1", "bob", start + Duration::minutes(3), Some("p1")),
        ];
        let roots = |order| -> Vec<String> {
            channel_rows(
                &records,
                None,
                format::local_day(start),
                order,
                Clock::Hours24,
            )
            .iter()
            .filter_map(|row| match row {
                Row::Post { root, .. } => Some(root.id.clone()),
                _ => None,
            })
            .collect()
        };
        // The reply makes p1 the newest activity.
        assert_eq!(roots(ChannelPostOrder::NewestFirst), ["p1", "p3", "p2"]);
        assert_eq!(roots(ChannelPostOrder::OldestFirst), ["p2", "p3", "p1"]);
        let rows = channel_rows(
            &records,
            None,
            format::local_day(start),
            ChannelPostOrder::NewestFirst,
            Clock::Hours24,
        );
        assert!(!rows.iter().any(|row| matches!(row, Row::Day(_))));
    }

    #[test]
    fn reactions_group_by_emoji_and_a_click_removes_yours() {
        let mut message = record("1", "ann", noon(), None);
        message.reactions_json = serde_json::json!([
            {"reaction_type": "like", "user_id": "ann", "user_name": null},
            {"reaction_type": "\u{1F44D}\u{1F3FD}", "user_id": "me", "user_name": null},
            {"reaction_type": "heart", "user_id": "bob", "user_name": null},
        ])
        .to_string();
        let list = reaction_list(&message, Some("me"));
        assert_eq!(list.len(), 2);
        assert_eq!(
            (list[0].emoji.as_str(), list[0].count, list[0].mine),
            ("\u{1F44D}", 2, true)
        );
        assert_eq!(list[0].key, "\u{1F44D}\u{1F3FD}");
        assert_eq!((list[1].key.as_str(), list[1].mine), ("heart", false));
        assert_eq!(
            quick_reactions().map(|(key, _)| key).collect::<Vec<_>>(),
            ["like", "heart", "laugh", "surprised"]
        );
    }

    /// The markup of the reply `a1` in a chat, and in a channel under the message it quotes.
    fn reply_markups(
        quoted: MessageRecord,
        body_html: &str,
        attachments_json: &str,
    ) -> [String; 2] {
        let mut answer = record("a1", "bob", noon(), None);
        answer.body_html = body_html.into();
        answer.attachments_json = attachments_json.into();
        let today = noon().date_naive();
        let clock = Clock::Hours24;
        let chat = chat_rows(&[quoted.clone(), answer.clone()], None, today, clock);
        answer.reply_to_id = Some(quoted.message_id.clone());
        let order = ChannelPostOrder::NewestFirst;
        let channel = channel_rows(&[quoted, answer], None, today, order, clock);
        [chat, channel].map(|rows| {
            rows.iter()
                .find_map(|row| match row {
                    Row::Message(item) if item.id == "a1" => Some(item.markup.clone()),
                    Row::Post { replies, .. } => replies.first().map(|item| item.markup.clone()),
                    _ => None,
                })
                .unwrap()
        })
    }

    #[test]
    fn replies_are_counted_under_their_message_unless_sent_to_the_chat_too() {
        let at = |minutes| noon() + Duration::minutes(minutes);
        let mut shared = record("r2", "ben", at(3), Some("a"));
        shared.shared_in_main = true;
        let conversation = shared.conversation_id.clone();
        let mut gone = record("r3", "ben", at(4), Some("a"));
        gone.deleted = true;
        let records = [
            record("a", "ana", at(0), None),
            record("r1", "ben", at(1), Some("a")),
            record("b", "cleo", at(2), None),
            shared,
            gone,
        ];
        let store = store::Store::open_in_memory().unwrap();
        store.upsert_messages(&records).unwrap();
        let records = store.messages(&conversation, None, 50).unwrap();
        let rows = threaded_rows(
            &records,
            &store.shared_reply_ids(&conversation).unwrap(),
            None,
            today(),
            Clock::current(),
            |root, newest| root == "a" && newest.message_id == "r2",
        );
        let shown: Vec<_> = rows
            .iter()
            .filter_map(|row| match row {
                Row::Message(item) => {
                    let thread = item.thread.as_ref().expect("threads");
                    Some((item.id.as_str(), thread.count, thread.is_new))
                }
                _ => None,
            })
            .collect();
        assert_eq!(shown, [("a", 2, true), ("b", 0, false), ("r2", 0, false)]);
    }

    #[test]
    fn a_quote_names_the_sender_of_the_loaded_message() {
        let mut poll = record("1792149081221", "", noon(), None);
        poll.sender_id = None;
        poll.sender_name = Some("Polls".into());
        let reference = (
            "<attachment id=\"1792149081221\"></attachment><p>please respond</p>",
            r#"[{"content_type":"messageReference","name":null,"url":null,"text":null,"id":"1792149081221","quote":{"message_id":"1792149081221","preview":"","sender_name":"Display Name"}}]"#,
        );
        let inline = (
            r#"<blockquote itemscope="" itemtype="http://schema.skype.com/Reply" itemid="1792149081221"><strong itemprop="mri" itemid="28:bot-guid">Display Name</strong><span itemprop="time" itemid="1792149081221"></span><p itemprop="preview"></p></blockquote><p>please respond</p>"#,
            "[]",
        );
        for (body, attachments) in [reference, inline] {
            for markup in reply_markups(poll.clone(), body, attachments) {
                assert!(markup.contains("Polls"), "{markup}");
                assert!(!markup.contains("Display Name"), "{markup}");
            }
        }
    }

    #[test]
    fn a_quote_keeps_its_own_sender_name_when_the_message_is_not_loaded() {
        let body = r#"<blockquote itemtype="http://schema.skype.com/Reply" itemid="q1"><strong itemprop="mri">Robin</strong><p itemprop="preview">old</p></blockquote><p>new</p>"#;
        for markup in reply_markups(record("other", "bob", noon(), None), body, "[]") {
            assert!(markup.contains("Robin"), "{markup}");
        }
    }

    #[test]
    fn edit_is_offered_when_the_box_can_hold_the_whole_message() {
        let mut plain = record("1", "me", noon(), None);
        plain.body_html = "<p>See you at ten</p>".to_owned();
        assert!(editable(&plain));
        let mut bold = plain.clone();
        bold.body_html = "<p>See you at <b>ten</b></p>".to_owned();
        assert!(editable(&bold));
        let mut link = plain.clone();
        link.body_html = "<p>See <a href=\"https://example.com\">the plan</a></p>".to_owned();
        assert!(editable(&link));
        let mut colored = plain.clone();
        colored.body_html = "<p>See <span style=\"color:#ff0000\">red</span></p>".to_owned();
        assert!(!editable(&colored));
        // A reply: the box holds its text, saving keeps the quote (Rusty Teams #748).
        let mut reply = plain.clone();
        reply.body_html = format!(
            "{}<p>Yes</p>",
            teams_core::quote_html(&teams_core::QuoteInfo {
                message_id: "0".to_owned(),
                preview: "Lunch?".to_owned(),
                sender_name: Some("Mei Lin".to_owned()),
            })
        );
        assert!(editable(&reply));
        // The box can name people, not everyone.
        let mut everyone = plain.clone();
        everyone.body_html = "<p><at id=\"0\">Everyone</at> lunch</p>".to_owned();
        everyone.mentions_json = r#"[{"name":"Everyone","id":0,"group":true}]"#.to_owned();
        assert!(!editable(&everyone));
    }

    #[test]
    fn receipts_say_sent_seen_or_who_saw_it_in_rustys_words() {
        let reader = |name: &str| teams_core::ReceiptReader {
            name: name.to_owned(),
            at: noon(),
        };
        let read = |readers, total_others| {
            receipt(&teams_core::ReceiptState::Read {
                readers,
                total_others,
            })
            .map(|receipt| (receipt.seen, receipt.label))
        };
        // A 1:1 chat says "Seen", without the time, as Rusty Teams' `state.receipt.seen`.
        assert_eq!(
            read(vec![reader("Bea")], 1),
            Some((true, "Seen".to_owned()))
        );
        assert_eq!(
            read(vec![reader("Bea"), reader("Cy")], 2),
            Some((true, "Seen by everyone".to_owned()))
        );
        assert_eq!(
            read(vec![reader("Bea"), reader("Cy")], 3),
            Some((true, "Seen by Bea, Cy".to_owned()))
        );
        assert_eq!(
            receipt(&teams_core::ReceiptState::Sent),
            Some(Receipt {
                seen: false,
                label: "Sent".to_owned()
            })
        );
        assert_eq!(receipt(&teams_core::ReceiptState::Unknown), None);
    }

    #[test]
    fn each_message_you_sent_gets_its_receipt() {
        let mut deleted = record("3", "me", noon(), None);
        deleted.deleted = true;
        let records = [
            record("1", "me", noon(), None),
            record("2", "ann", noon(), None),
            deleted,
            record("4", "me", noon(), None),
        ];
        let mut rows = chat_rows(
            &records,
            Some("me"),
            format::local_day(noon()),
            Clock::Hours24,
        );
        let asked = std::cell::RefCell::new(Vec::new());
        add_receipts(&mut rows, |id| {
            asked.borrow_mut().push(id.to_owned());
            if id == "1" {
                teams_core::ReceiptState::Read {
                    readers: Vec::new(),
                    total_others: 1,
                }
            } else {
                teams_core::ReceiptState::Sent
            }
        });
        assert_eq!(asked.into_inner(), ["1", "4"]);
        let shown: Vec<(&str, Option<&str>)> = rows
            .iter()
            .filter_map(|row| match row {
                Row::Message(item) => Some((
                    item.id.as_str(),
                    item.receipt.as_ref().map(|receipt| receipt.label.as_str()),
                )),
                _ => None,
            })
            .collect();
        assert_eq!(
            shown,
            [
                ("1", Some("Seen")),
                ("2", None),
                ("3", None),
                ("4", Some("Sent"))
            ]
        );
    }

    #[test]
    fn any_teams_reaction_key_shows_its_emoji_without_skin_tone() {
        let key = chatsvc::reaction_key("\u{1F923}").expect("Teams has a key for it");
        assert_eq!(reaction_emoji(&key), "\u{1F923}");
        let toned = chatsvc::reaction_key("\u{1F44D}\u{1F3FD}").expect("a toned like");
        assert_eq!(reaction_emoji(&toned), "\u{1F44D}");
        assert_eq!(reaction_emoji("like"), "\u{1F44D}");
        // ❤ is drawn in colour only with the variation sign; emoji from the emoji blocks and
        // sequences are drawn as they are.
        assert_eq!(shown_emoji(&reaction_emoji("heart")), "\u{2764}\u{FE0F}");
        assert_eq!(shown_emoji("\u{1F44D}"), "\u{1F44D}");
        assert_eq!(shown_emoji("\u{2764}\u{FE0F}"), "\u{2764}\u{FE0F}");
    }

    /// A forward as Graph serves it: the comment, the attachment marker and the original.
    fn forward_record(comment: &str, attachment: serde_json::Value) -> MessageRecord {
        let mut record = record("f", "bob", noon(), None);
        record.body_html = format!("{comment}<attachment id=\"9\"></attachment>");
        record.attachments_json = serde_json::json!([attachment]).to_string();
        record
    }

    fn original(sent: DateTime<Utc>) -> serde_json::Value {
        serde_json::json!({
            "content_type": "forwardedMessageReference",
            "id": "9",
            "content": serde_json::json!({
                "originalMessageId": "9",
                "originalMessageContent": "<p>original <b>words</b></p>",
                "originalSentDateTime": sent.to_rfc3339(),
                "originalMessageSender": {"user": {"id": "orig", "displayName": null}},
            })
            .to_string(),
        })
    }

    fn only_message(rows: &[Row]) -> &MessageItem {
        match rows {
            [Row::Day(_), Row::Message(item)] => item,
            other => panic!("expected one message, got {other:?}"),
        }
    }

    #[test]
    fn a_forward_shows_its_original_under_the_comment() {
        let sent = noon() - Duration::days(1);
        let records = [forward_record("<p>FYI</p>", original(sent))];
        let mut rows = chat_rows(
            &records,
            Some("me"),
            format::local_day(noon()),
            Clock::Hours24,
        );
        let item = only_message(&rows);
        assert!(item.forwarded);
        assert_eq!(item.markup, "FYI");
        assert!(has_text(item));
        assert_eq!(
            item.forwards,
            [Forward {
                sender_id: Some("orig".into()),
                sender_name: None,
                time: Some(format::post_time(
                    sent,
                    format::local_day(noon()),
                    Clock::Hours24
                )),
                markup: "original <b>words</b>".into(),
                plain: "original words".into(),
                state: teams_core::ForwardState::Ready,
            }]
        );
        assert!(
            item.forwards[0]
                .time
                .as_deref()
                .unwrap()
                .starts_with("Yesterday ")
        );
        // The sender Graph names by id only gets the name the cache knows, asked for once.
        let asked = std::cell::RefCell::new(Vec::new());
        name_forwards(&mut rows, |ids| {
            asked.borrow_mut().push(ids.to_vec());
            HashMap::from([("orig".to_owned(), "Priya Nair".to_owned())])
        });
        assert_eq!(asked.into_inner(), [vec!["orig".to_owned()]]);
        let item = only_message(&rows);
        assert_eq!(item.forwards[0].sender_name.as_deref(), Some("Priya Nair"));
        // Named already: nothing more to ask.
        name_forwards(&mut rows, |_| panic!("no name is missing"));
    }

    #[test]
    fn a_forward_without_its_original_says_it_loads_or_is_not_available() {
        let loading = serde_json::json!({
            "content_type": "forwardedMessageReference",
            "id": "9",
            "content": null,
        });
        let records = [forward_record("", loading.clone())];
        let rows = chat_rows(&records, None, format::local_day(noon()), Clock::Hours24);
        let item = only_message(&rows);
        // No comment: no empty line and no "[Attachment]" above the card.
        assert_eq!(item.markup, "");
        assert!(!has_text(item));
        let [forward] = item.forwards.as_slice() else {
            panic!("expected one forward, got {:?}", item.forwards);
        };
        assert_eq!(forward.state, teams_core::ForwardState::Loading);
        assert_eq!(forward.plain, teams_core::FORWARD_LOADING_TEXT);
        assert_eq!(forward.markup, "<i>Loading forwarded message</i>");
        assert_eq!(
            (forward.sender_name.as_ref(), forward.time.as_ref()),
            (None, None)
        );

        let mut unavailable = loading;
        unavailable["unavailable"] = true.into();
        let records = [forward_record("", unavailable)];
        let rows = chat_rows(&records, None, format::local_day(noon()), Clock::Hours24);
        let forward = &only_message(&rows).forwards[0];
        assert_eq!(forward.state, teams_core::ForwardState::Unavailable);
        assert_eq!(forward.plain, "Original message not available");
        assert_eq!(forward.markup, "<i>Original message not available</i>");
    }

    #[test]
    fn a_forward_quoted_in_the_body_is_labelled_and_a_deleted_one_is_not() {
        let mut quoted = record("q", "bob", noon(), None);
        quoted.body_html = r#"<blockquote itemscope="" itemtype="http://schema.skype.com/Forward" itemid="1"><p>old</p></blockquote>"#.into();
        let rows = chat_rows(
            std::slice::from_ref(&quoted),
            None,
            format::local_day(noon()),
            Clock::Hours24,
        );
        let item = only_message(&rows);
        assert!(item.forwarded);
        assert!(item.forwards.is_empty());
        assert!(item.markup.contains("old"));

        let mut deleted = forward_record("<p>FYI</p>", original(noon()));
        deleted.deleted = true;
        let rows = chat_rows(&[deleted], None, format::local_day(noon()), Clock::Hours24);
        let item = only_message(&rows);
        assert!(!item.forwarded);
        assert!(item.forwards.is_empty());
    }

    #[test]
    fn channel_posts_and_replies_show_their_forwards_too() {
        let post = forward_record("", original(noon()));
        let mut reply = forward_record("<p>again</p>", original(noon()));
        reply.message_id = "r".into();
        reply.reply_to_id = Some("f".into());
        let mut rows = channel_rows(
            &[post, reply],
            None,
            format::local_day(noon()),
            ChannelPostOrder::OldestFirst,
            Clock::Hours24,
        );
        name_forwards(&mut rows, |_| {
            HashMap::from([("orig".to_owned(), "Priya Nair".to_owned())])
        });
        let [Row::Post { root, replies }] = rows.as_slice() else {
            panic!("expected one post, got {rows:?}");
        };
        for item in std::iter::once(root).chain(replies) {
            assert_eq!(item.forwards.len(), 1, "{}", item.id);
            assert_eq!(item.forwards[0].sender_name.as_deref(), Some("Priya Nair"));
        }
    }
}
