//! Forward, as in Teams and Rusty Teams' `forward_dialog.rs`: pick a chat or channel, add a
//! message if you like, and the message (or up to five, oldest first) goes there as a forward.
//! Texts are Rusty Teams' `forward.*` locale strings.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use chrono::{DateTime, Local};
use gtk::{gdk, glib, pango};
use store::MessageRecord;

use super::rows::{MessageItem, Row};
use super::sidebar::Place;
use super::{Ctx, Target};
use crate::backend::Command;
use crate::format::{self, Clock};
use crate::i18n::{gettext, tr, trn};

/// Chats and channels the search lists at most.
const MAX_RESULTS: usize = 8;
/// Lines of a message in the preview; several messages get fewer each.
const PREVIEW_LINES: i32 = 4;
const MULTI_PREVIEW_LINES: i32 = 2;

pub fn title() -> String {
    gettext("Forward this message")
}

pub fn subtitle() -> String {
    gettext("You can forward to any chat or channel.")
}

fn search_placeholder() -> String {
    gettext("Search chats and channels")
}

fn message_placeholder() -> String {
    gettext("Add a message (optional)")
}

pub fn action() -> String {
    gettext("Forward")
}

/// A message without text: a picture or a file.
fn attachment() -> String {
    gettext("Attachment")
}

fn nothing_found() -> String {
    gettext("No chats or channels found")
}

/// The message menu in a chat: Forward opens these two, as Rusty Teams' `state.forward.*`.
pub fn this_message() -> String {
    gettext("This message")
}

pub fn multiple_messages() -> String {
    gettext("Multiple messages")
}

pub fn select_message() -> String {
    gettext("Select message")
}

pub fn next() -> String {
    gettext("Next")
}

/// Messages and pictures one forward takes at most, as Rusty Teams' `FORWARD_SELECTION_LIMIT`
/// and `FORWARD_IMAGE_LIMIT`; the chat service takes no more messages either.
const SELECTION_LIMIT: usize = chatsvc::MAX_FORWARD_MESSAGES;
const IMAGE_LIMIT: usize = 5;
fn limit_reason() -> String {
    gettext("You can only forward up to 5 messages at a time.")
}

fn image_limit_reason() -> String {
    gettext("Messages with more than 5 images can't be forwarded.")
}

/// A deleted message or a call's line.
pub fn default_reason() -> String {
    gettext("This message can't be forwarded.")
}

/// "2 selected", under the messages while choosing them.
pub fn selected(count: usize) -> String {
    trn!("{count} selected", "{count} selected", count, count = count)
}

/// "Forwarded to Release planning".
pub fn sent_to(title: &str) -> String {
    tr!("Forwarded to {title}", title = title)
}

/// "To: Release planning", the chosen chat or channel.
pub fn to(title: &str) -> String {
    tr!("To: {title}", title = title)
}

/// "Not forwarded: <reason>", in the dialog or, once it was closed, as a toast.
pub fn not_forwarded(reason: &str) -> String {
    tr!("Not forwarded: {reason}", reason = reason)
}

/// A message's check while choosing them, as screen readers name it.
pub fn select_label(author: &str, time: &str) -> String {
    tr!(
        "Select message from {author}, {time}",
        author = author,
        time = time,
    )
}

/// What is forwarded: 1 to 5 messages of one conversation, oldest first (Rusty Teams'
/// `ForwardSource`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    pub conversation_id: String,
    pub messages: Vec<Item>,
}

/// One message in the preview, as Rusty Teams' `ForwardItem`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub message_id: String,
    pub author: String,
    pub time: String,
    pub text: String,
}

impl Source {
    pub fn message_ids(&self) -> Vec<String> {
        self.messages
            .iter()
            .map(|item| item.message_id.clone())
            .collect()
    }
}

/// The messages checked for one forward, as Rusty Teams' `ForwardSelection`: the one whose menu
/// started it first, then as checked; at most 5.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    message_ids: Vec<String>,
}

impl Selection {
    pub fn starting_with(message_id: &str) -> Self {
        Selection {
            message_ids: vec![message_id.to_owned()],
        }
    }

    pub fn contains(&self, message_id: &str) -> bool {
        self.message_ids
            .iter()
            .any(|selected| selected == message_id)
    }

    pub fn len(&self) -> usize {
        self.message_ids.len()
    }

    fn is_full(&self) -> bool {
        self.message_ids.len() >= SELECTION_LIMIT
    }

    /// Takes a checked message out or a new one in; false when the limit refuses it.
    pub fn toggle(&mut self, message_id: &str) -> bool {
        if let Some(position) = self
            .message_ids
            .iter()
            .position(|selected| selected == message_id)
        {
            self.message_ids.remove(position);
            return true;
        }
        if self.is_full() {
            return false;
        }
        self.message_ids.push(message_id.to_owned());
        true
    }

    /// The checked messages among `rows` (a chat's, oldest first), in that order.
    pub fn ordered_ids(&self, rows: &[Row]) -> Vec<String> {
        messages(rows)
            .filter(|item| self.contains(&item.id))
            .map(|item| item.id.clone())
            .collect()
    }

    /// The pictures in the checked messages.
    pub fn image_count(&self, rows: &[Row]) -> usize {
        messages(rows)
            .filter(|item| self.contains(&item.id))
            .map(|item| item.images.len())
            .sum()
    }

    /// Lets go of checked messages that `rows` no longer lists or shows deleted: they would not
    /// be forwarded.
    pub fn drop_gone(&mut self, rows: &[Row]) {
        self.message_ids
            .retain(|id| messages(rows).any(|item| item.id == *id && !item.deleted));
    }
}

fn messages(rows: &[Row]) -> impl Iterator<Item = &MessageItem> {
    rows.iter().filter_map(|row| match row {
        Row::Message(item) => Some(item),
        _ => None,
    })
}

/// Why a message cannot be checked now, in Rusty Teams' words (`block_reason`); `None` when it
/// can. `None` for `item` is a call's line, never forwarded. Conflux lists no unsent or
/// scheduled messages, so their reasons do not come up.
pub fn block_reason(
    item: Option<&MessageItem>,
    selection: &Selection,
    selected_images: usize,
) -> Option<String> {
    let Some(item) = item else {
        return Some(default_reason());
    };
    if selection.contains(&item.id) {
        return None;
    }
    if item.deleted {
        return Some(default_reason());
    }
    if !item.images.is_empty() && selected_images + item.images.len() > IMAGE_LIMIT {
        return Some(image_limit_reason());
    }
    if selection.is_full() {
        return Some(limit_reason());
    }
    None
}

/// The messages to forward from the cached records, as Rusty Teams' `request_forward_messages`:
/// deleted ones left out, oldest first, at most 5. `records` come in the conversation's order,
/// which messages sent at the same time keep. `None` when nothing is left.
pub fn source(
    conversation_id: &str,
    mut records: Vec<MessageRecord>,
    now: DateTime<Local>,
    clock: Clock,
) -> Option<Source> {
    records.retain(|record| !record.deleted);
    if records.is_empty() {
        return None;
    }
    records.sort_by_key(|record| record.created_at);
    records.truncate(chatsvc::MAX_FORWARD_MESSAGES);
    Some(Source {
        conversation_id: conversation_id.to_owned(),
        messages: records
            .iter()
            .map(|record| Item {
                message_id: record.message_id.clone(),
                author: record
                    .sender_name
                    .clone()
                    .filter(|name| !name.trim().is_empty())
                    .unwrap_or_else(|| gettext("Unknown")),
                time: format::list_time(record.created_at, now, clock),
                text: message_text(record),
            })
            .collect(),
    })
}

/// Rusty Teams' `message_text`: the message's own text without its reply quote, then the text of
/// what it forwards.
fn message_text(record: &MessageRecord) -> String {
    let own = teams_core::readable_text(record);
    (!own.is_empty())
        .then_some(own)
        .into_iter()
        .chain(teams_core::forwarded_texts(record))
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn preview_lines(message_count: usize) -> i32 {
    if message_count > 1 {
        MULTI_PREVIEW_LINES
    } else {
        PREVIEW_LINES
    }
}

/// Forward is offered once a chat or channel is chosen, and not while one is on its way.
pub fn can_forward(chosen: bool, sending: bool) -> bool {
    chosen && !sending
}

/// Rusty Teams' `fuzzy::rank` (`crates/ui/base/src/fuzzy.rs`): without a query the places keep
/// their order; with one, those holding its letters in order, best first.
pub fn rank(query: &str, places: &[Place], limit: usize) -> Vec<Place> {
    if query.trim().is_empty() {
        return places.iter().take(limit).cloned().collect();
    }
    let mut scored: Vec<(i64, usize, usize)> = places
        .iter()
        .enumerate()
        .filter_map(|(index, place)| {
            score(query, &place.label).map(|score| (score, place.label.chars().count(), index))
        })
        .collect();
    scored.sort_by(|left, right| {
        right
            .0
            .cmp(&left.0)
            .then(left.1.cmp(&right.1))
            .then(left.2.cmp(&right.2))
    });
    scored
        .into_iter()
        .take(limit)
        .map(|(_, _, index)| places[index].clone())
        .collect()
}

fn score(query: &str, candidate: &str) -> Option<i64> {
    let query: Vec<char> = query
        .to_lowercase()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    if query.is_empty() {
        return Some(0);
    }
    let lowered: Vec<char> = candidate.to_lowercase().chars().collect();
    let plain = score_in(&query, &lowered, false);
    let word_starts = score_in(&query, &lowered, true);
    plain.max(word_starts)
}

fn is_word_start(candidate: &[char], index: usize) -> bool {
    index == 0 || !candidate[index - 1].is_alphanumeric()
}

/// Each letter found after the one before; letters next to each other and at word starts count
/// more, gaps less.
fn score_in(query: &[char], candidate: &[char], prefer_word_starts: bool) -> Option<i64> {
    let mut score = 0i64;
    let mut position = 0usize;
    let mut previous: Option<usize> = None;
    for &wanted in query {
        let mut occurrences =
            (position..candidate.len()).filter(|&index| candidate[index] == wanted);
        let found = if prefer_word_starts {
            (position..candidate.len())
                .find(|&index| candidate[index] == wanted && is_word_start(candidate, index))
                .or_else(|| occurrences.next())?
        } else {
            occurrences.next()?
        };
        score += 10;
        if previous.is_some_and(|previous| previous + 1 == found) {
            score += 15;
        }
        if is_word_start(candidate, found) {
            score += 20;
        } else {
            score -= (found - previous.map_or(0, |previous| previous + 1)) as i64;
        }
        previous = Some(found);
        position = found + 1;
    }
    Some(score)
}

type Sent = Box<dyn Fn(&Target)>;
type Failed = Box<dyn Fn(&str)>;

struct Dialog {
    dialog: adw::Dialog,
    context: Ctx,
    source: Source,
    places: Vec<Place>,
    /// The places listed under the search, in their order.
    shown: RefCell<Vec<Place>>,
    target: RefCell<Option<Place>>,
    sending: Cell<bool>,
    /// Closed, also while forwarding: the answer then goes to `sent` or `failed` only.
    closed: Cell<bool>,
    search: gtk::SearchEntry,
    results: gtk::ListBox,
    nothing_found: gtk::Label,
    picker: gtk::Box,
    chosen_list: gtk::ListBox,
    comment: adw::EntryRow,
    forward: gtk::Button,
    error: adw::Banner,
    sent: Sent,
    failed: Failed,
}

/// Opens the dialog over `parent`; `sent` hears where the messages went once they did, and
/// `failed` what to say when they did not and the dialog was closed before the answer came.
pub fn show(
    parent: &impl IsA<gtk::Widget>,
    context: &Ctx,
    source: Source,
    sent: impl Fn(&Target) + 'static,
    failed: impl Fn(&str) + 'static,
) -> adw::Dialog {
    let data = context.backend.store.sidebar().unwrap_or_default();
    let places = super::sidebar::places(&data, context.me().as_deref());
    let dialog = adw::Dialog::builder()
        .title(title())
        .content_width(500)
        .content_height(640)
        .build();
    let cancel = gtk::Button::builder().label(gettext("Cancel")).build();
    let forward = gtk::Button::builder()
        .label(action())
        .css_classes(["suggested-action"])
        .sensitive(false)
        .build();
    let header = adw::HeaderBar::builder()
        .show_start_title_buttons(false)
        .show_end_title_buttons(false)
        .title_widget(&adw::WindowTitle::new(&title(), &subtitle()))
        .build();
    header.pack_start(&cancel);
    header.pack_end(&forward);
    let error = adw::Banner::new("");
    // The server's words, as written.
    error.set_use_markup(false);

    let search = gtk::SearchEntry::builder()
        .placeholder_text(search_placeholder())
        .search_delay(0)
        .build();
    search.update_property(&[gtk::accessible::Property::Label(&search_placeholder())]);
    let results = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::Single)
        .css_classes(["boxed-list"])
        .build();
    results.update_property(&[gtk::accessible::Property::Label(&gettext(
        "Chats and channels",
    ))]);
    let nothing_found = gtk::Label::builder()
        .label(nothing_found())
        .css_classes(["dimmed"])
        .margin_top(6)
        .visible(false)
        .build();
    let picker = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .build();
    picker.append(&search);
    picker.append(&results);
    picker.append(&nothing_found);
    let chosen_list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .visible(false)
        .build();

    let preview = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(6)
        .accessible_role(gtk::AccessibleRole::Group)
        .build();
    preview.update_property(&[gtk::accessible::Property::Label(
        &if source.messages.len() > 1 {
            gettext("Messages to forward")
        } else {
            gettext("Message to forward")
        },
    )]);
    let lines = preview_lines(source.messages.len());
    for item in &source.messages {
        preview.append(&preview_card(item, lines));
    }
    let comment = adw::EntryRow::builder()
        .title(message_placeholder())
        .build();
    let comment_list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build();
    comment_list.append(&comment);

    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(18)
        .margin_top(12)
        .margin_bottom(18)
        .margin_start(12)
        .margin_end(12)
        .build();
    // The message first: the list of places below it can be long until one is chosen.
    content.append(&preview);
    content.append(&picker);
    content.append(&chosen_list);
    content.append(&comment_list);
    let scroller = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(
            &adw::Clamp::builder()
                .maximum_size(560)
                .child(&content)
                .build(),
        )
        .build();
    let view = adw::ToolbarView::new();
    view.add_top_bar(&header);
    view.add_top_bar(&error);
    view.set_content(Some(&scroller));
    dialog.set_child(Some(&view));

    let this = Rc::new(Dialog {
        dialog: dialog.clone(),
        context: context.clone(),
        source,
        places,
        shown: RefCell::default(),
        target: RefCell::default(),
        sending: Cell::new(false),
        closed: Cell::new(false),
        search: search.clone(),
        results,
        nothing_found,
        picker,
        chosen_list,
        comment,
        forward,
        error,
        sent: Box::new(sent),
        failed: Box::new(failed),
    });
    this.connect(&cancel);
    this.list("");
    // The handlers hold it weakly: it lives while the dialog is open.
    let open = RefCell::new(Some(this));
    dialog.connect_closed(move |_| {
        if let Some(this) = open.borrow_mut().take() {
            this.closed.set(true);
        }
    });
    dialog.present(Some(parent));
    // The dialog gives the focus to this once it is shown: typing searches at once.
    dialog.set_focus(Some(&search));
    // The menu that opened the dialog gives the focus back to the window a frame later, which
    // makes the dialog fall back to its first button: the first focus it takes goes here.
    let first_focus = Rc::new(Cell::new(None));
    let handler = dialog.connect_focus_widget_notify(glib::clone!(
        #[strong]
        first_focus,
        #[weak]
        search,
        move |dialog| {
            let Some(focus) = dialog.focus() else {
                return;
            };
            if let Some(handler) = first_focus.take() {
                dialog.disconnect(handler);
            }
            if !focus.is_ancestor(&search) {
                search.grab_focus();
            }
        }
    ));
    first_focus.set(Some(handler));
    dialog
}

/// A message to forward, a few lines of it, as Rusty Teams' `preview_quote`.
fn preview_card(item: &Item, lines: i32) -> gtk::Box {
    let card = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(2)
        .css_classes(["forward-card"])
        .build();
    let header = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    header.append(
        &gtk::Label::builder()
            .label(&item.author)
            .ellipsize(pango::EllipsizeMode::End)
            .xalign(0.0)
            .css_classes(["caption-heading"])
            .build(),
    );
    header.append(
        &gtk::Label::builder()
            .label(&item.time)
            .css_classes(["caption", "dimmed"])
            .build(),
    );
    card.append(&header);
    let (text, lines) = preview_text(&item.text, lines);
    card.append(
        &gtk::Label::builder()
            .label(text)
            .wrap(true)
            .wrap_mode(pango::WrapMode::WordChar)
            .lines(lines)
            .ellipsize(pango::EllipsizeMode::End)
            .xalign(0.0)
            .build(),
    );
    card
}

/// The text for a preview of `lines` lines, and how many lines each of its paragraphs may wrap
/// to: Pango limits the lines of each paragraph, not of the whole text. At most `lines`
/// paragraphs stay, the last with an ellipsis when more followed, and they share the lines, so
/// all of them together never take more than `lines`.
fn preview_text(text: &str, lines: i32) -> (String, i32) {
    let text = text.trim();
    if text.is_empty() {
        return (attachment(), lines);
    }
    let paragraphs: Vec<&str> = text.lines().map(str::trim_end).collect();
    let kept = paragraphs.len().min(lines.max(1) as usize);
    let mut shown = paragraphs[..kept].join("\n");
    if kept < paragraphs.len() {
        shown.push('…');
    }
    (shown, (lines / kept as i32).max(1))
}

impl Dialog {
    fn connect(self: &Rc<Self>, cancel: &gtk::Button) {
        let dialog = self.dialog.downgrade();
        cancel.connect_clicked(move |_| {
            if let Some(dialog) = dialog.upgrade() {
                dialog.close();
            }
        });
        // The search takes Escape for itself (stop-search): it closes the dialog all the same.
        let dialog = self.dialog.downgrade();
        self.search.connect_stop_search(move |_| {
            if let Some(dialog) = dialog.upgrade() {
                dialog.close();
            }
        });
        let weak = Rc::downgrade(self);
        self.search.connect_search_changed(move |entry| {
            if let Some(this) = weak.upgrade() {
                this.list(&entry.text());
            }
        });
        let weak = Rc::downgrade(self);
        self.search.connect_activate(move |_| {
            if let Some(this) = weak.upgrade() {
                let index = this.results.selected_row().map_or(0, |row| row.index());
                this.choose(index);
            }
        });
        // Up and Down move through the list while typing goes on in the search.
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(self);
        keys.connect_key_pressed(move |_, key, _, _| {
            let step = match key {
                gdk::Key::Down | gdk::Key::KP_Down => 1,
                gdk::Key::Up | gdk::Key::KP_Up => -1,
                _ => return glib::Propagation::Proceed,
            };
            if let Some(this) = weak.upgrade() {
                this.highlight(step);
            }
            glib::Propagation::Stop
        });
        self.search.add_controller(keys);
        let weak = Rc::downgrade(self);
        self.results.connect_row_activated(move |_, row| {
            if let Some(this) = weak.upgrade() {
                this.choose(row.index());
            }
        });
        let weak = Rc::downgrade(self);
        self.comment.connect_entry_activated(move |_| {
            if let Some(this) = weak.upgrade() {
                this.send();
            }
        });
        let weak = Rc::downgrade(self);
        self.forward.connect_clicked(move |_| {
            if let Some(this) = weak.upgrade() {
                this.send();
            }
        });
    }

    /// The places matching `query`, the first one highlighted for Enter.
    fn list(&self, query: &str) {
        let found = rank(query, &self.places, MAX_RESULTS);
        while let Some(child) = self.results.first_child() {
            self.results.remove(&child);
        }
        for place in &found {
            let row = adw::ActionRow::builder()
                .title(&place.target.title)
                .subtitle(&place.kind)
                .use_markup(false)
                .title_lines(1)
                .subtitle_lines(1)
                .activatable(true)
                .build();
            row.add_prefix(&self.avatar(place, 32));
            self.results.append(&row);
        }
        self.results.set_visible(!found.is_empty());
        self.nothing_found.set_visible(found.is_empty());
        if let Some(first) = self.results.row_at_index(0) {
            self.results.select_row(Some(&first));
        }
        *self.shown.borrow_mut() = found;
    }

    /// Moves the highlighted row up or down, keeping it in sight.
    fn highlight(&self, step: i32) {
        let count = self.shown.borrow().len() as i32;
        if count == 0 {
            return;
        }
        let current = self.results.selected_row().map_or(-1, |row| row.index());
        let next = (current + step).clamp(0, count - 1);
        if let Some(row) = self.results.row_at_index(next) {
            self.results.select_row(Some(&row));
            if let Some(viewport) = self
                .results
                .ancestor(gtk::Viewport::static_type())
                .and_downcast::<gtk::Viewport>()
            {
                viewport.scroll_to(&row, None);
            }
        }
    }

    /// A chat's picture as in the list, the calendar for a meeting chat, the team's initials for
    /// a channel.
    fn avatar(&self, place: &Place, size: i32) -> adw::Avatar {
        if place.target.channel {
            return adw::Avatar::new(size, Some(&place.kind), true);
        }
        if place.meeting {
            let avatar = adw::Avatar::new(size, Some(&place.target.title), false);
            avatar.set_icon_name(Some("x-office-calendar-symbolic"));
            return avatar;
        }
        self.context
            .avatar(place.avatar_user.as_deref(), &place.target.title, size)
    }

    /// The place in the list at `index` becomes the target: "To: …" in place of the search, and
    /// the message box takes the focus.
    fn choose(self: &Rc<Self>, index: i32) {
        let place = usize::try_from(index)
            .ok()
            .and_then(|index| self.shown.borrow().get(index).cloned());
        let Some(place) = place else {
            return;
        };
        let row = adw::ActionRow::builder()
            .title(to(&place.target.title))
            .subtitle(&place.kind)
            .use_markup(false)
            .title_lines(1)
            .subtitle_lines(1)
            .build();
        row.add_prefix(&self.avatar(&place, 32));
        let clear = gtk::Button::builder()
            .icon_name("window-close-symbolic")
            .tooltip_text(tr!("Remove {name}", name = place.target.title))
            .valign(gtk::Align::Center)
            .css_classes(["flat", "circular"])
            .build();
        let weak = Rc::downgrade(self);
        clear.connect_clicked(move |_| {
            if let Some(this) = weak.upgrade() {
                this.clear();
            }
        });
        row.add_suffix(&clear);
        while let Some(child) = self.chosen_list.first_child() {
            self.chosen_list.remove(&child);
        }
        self.chosen_list.append(&row);
        *self.target.borrow_mut() = Some(place);
        self.error.set_revealed(false);
        self.picker.set_visible(false);
        self.chosen_list.set_visible(true);
        self.update_forward();
        self.comment.grab_focus();
    }

    /// Back to the search for another chat or channel; not while forwarding.
    fn clear(&self) {
        if self.sending.get() {
            return;
        }
        self.target.borrow_mut().take();
        self.error.set_revealed(false);
        self.chosen_list.set_visible(false);
        self.picker.set_visible(true);
        self.update_forward();
        self.search.grab_focus();
    }

    fn update_forward(&self) {
        self.forward.set_sensitive(can_forward(
            self.target.borrow().is_some(),
            self.sending.get(),
        ));
    }

    fn send(self: &Rc<Self>) {
        let Some(place) = self.target.borrow().clone() else {
            return;
        };
        if self.sending.get() {
            return;
        }
        self.sending.set(true);
        self.update_forward();
        self.error.set_revealed(false);
        self.forward.set_child(Some(&adw::Spinner::new()));
        self.forward
            .update_property(&[gtk::accessible::Property::Label(&action())]);
        // Escape and Cancel still close the dialog, as in Rusty Teams; the answer then comes in
        // the conversation. Nothing here forwards again: `sending` holds until the answer.
        let (done, reply) = async_channel::bounded(1);
        self.context.stop_keeping_unread(&place.target.id);
        self.context.backend.send(Command::Forward {
            source_conversation_id: self.source.conversation_id.clone(),
            target_conversation_id: place.target.id.clone(),
            message_ids: self.source.message_ids(),
            comment: self.comment.text().trim().to_owned(),
            done,
        });
        let this = self.clone();
        glib::spawn_future_local(async move {
            let outcome = reply
                .recv()
                .await
                .unwrap_or_else(|_| Err(gettext("cancelled")));
            this.sending.set(false);
            this.forward.set_label(&action());
            this.update_forward();
            let closed = this.closed.get();
            match outcome {
                Ok(()) => {
                    if !closed {
                        this.dialog.close();
                    }
                    (this.sent)(&place.target);
                }
                Err(reason) if closed => (this.failed)(&not_forwarded(&reason)),
                Err(reason) => {
                    this.error.set_title(&not_forwarded(&reason));
                    this.error.set_revealed(true);
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration, TimeZone, Utc};

    fn place(label: &str) -> Place {
        Place {
            target: Target {
                id: format!("id-{label}"),
                title: label.to_owned(),
                subtitle: String::new(),
                channel: false,
                thread_root: None,
            },
            label: label.to_owned(),
            kind: "Chat".to_owned(),
            avatar_user: None,
            meeting: false,
        }
    }

    fn titles(found: &[Place]) -> Vec<&str> {
        found
            .iter()
            .map(|place| place.target.title.as_str())
            .collect()
    }

    #[test]
    fn an_empty_query_keeps_the_recent_order_and_caps_the_list() {
        let many: Vec<Place> = (0..12)
            .map(|number| place(&format!("Chat {number:02}")))
            .collect();
        let found = rank("", &many, MAX_RESULTS);
        assert_eq!(found.len(), MAX_RESULTS);
        assert_eq!(titles(&found)[0], "Chat 00");
        assert_eq!(titles(&found)[7], "Chat 07");
        assert_eq!(rank("  ", &many, 3).len(), 3);
    }

    #[test]
    fn a_query_keeps_matching_places_best_first() {
        let places = [place("Release"), place("Mara"), place("Atlas")];
        assert_eq!(titles(&rank("rel", &places, 8)), ["Release"]);
        assert!(rank("zzz", &places, 8).is_empty());
        // Initials beat letters inside a word, and case does not count.
        let people = [
            place("QA cw review"),
            place("Ada Lovelace, Christoph Wiechert"),
            place("Christoph Wiechert"),
        ];
        assert_eq!(
            titles(&rank("CW", &people, 3)),
            [
                "Christoph Wiechert",
                "Ada Lovelace, Christoph Wiechert",
                "QA cw review"
            ]
        );
    }

    #[test]
    fn a_channel_is_found_by_its_team_too() {
        let mut general = place("General");
        general.label = "Platform Team / General".to_owned();
        let places = [place("Lunch crew"), general];
        assert_eq!(titles(&rank("platform", &places, 8)), ["General"]);
    }

    #[test]
    fn forwarding_needs_a_target_and_no_forward_on_its_way() {
        assert!(!can_forward(false, false));
        assert!(can_forward(true, false));
        assert!(!can_forward(true, true));
    }

    #[test]
    fn several_messages_get_shorter_previews() {
        assert_eq!(preview_lines(1), PREVIEW_LINES);
        assert_eq!(preview_lines(5), MULTI_PREVIEW_LINES);
    }

    fn record(id: &str, minutes: i64, html: &str) -> MessageRecord {
        MessageRecord {
            conversation_id: "chat".into(),
            message_id: id.into(),
            sender_id: Some("ann".into()),
            sender_name: Some("Ann Lee".into()),
            created_at: Utc.with_ymd_and_hms(2026, 12, 14, 9, 0, 0).unwrap()
                + Duration::minutes(minutes),
            body_html: html.into(),
            attachments_json: "[]".into(),
            reactions_json: "[]".into(),
            mentions_json: "[]".into(),
            links_json: "[]".into(),
            ..MessageRecord::default()
        }
    }

    #[test]
    fn the_source_holds_up_to_five_messages_oldest_first_without_deleted_ones() {
        let now = Local.with_ymd_and_hms(2026, 12, 14, 18, 0, 0).unwrap();
        let mut deleted = record("gone", 0, "<p>gone</p>");
        deleted.deleted = true;
        let mut records = vec![deleted.clone()];
        records.extend(
            (1..=6)
                .rev()
                .map(|n| record(&format!("m{n}"), n, "<p>hi</p>")),
        );
        let source = source("chat", records, now, Clock::Hours24).unwrap();
        assert_eq!(source.conversation_id, "chat");
        assert_eq!(source.message_ids(), ["m1", "m2", "m3", "m4", "m5"]);
        let first = &source.messages[0];
        assert_eq!(
            (first.author.as_str(), first.text.as_str()),
            ("Ann Lee", "hi")
        );
        assert_eq!(
            first.time,
            format::list_time(record("m1", 1, "").created_at, now, Clock::Hours24)
        );
        // Nothing left to forward.
        assert_eq!(
            super::source("chat", vec![deleted], now, Clock::Hours24),
            None
        );
    }

    #[test]
    fn messages_sent_at_the_same_time_keep_the_conversation_order() {
        let now = Local.with_ymd_and_hms(2026, 12, 14, 18, 0, 0).unwrap();
        let records = vec![
            record("m9", 2, ""),
            record("m3", 1, ""),
            record("m7", 1, ""),
            record("m1", 1, ""),
        ];
        let source = source("chat", records, now, Clock::Hours24).unwrap();
        assert_eq!(source.message_ids(), ["m3", "m7", "m1", "m9"]);
    }

    #[test]
    fn a_forward_is_previewed_by_its_comment_and_original() {
        let mut forward = record("f", 0, r#"<p>FYI</p><attachment id="9"></attachment>"#);
        forward.attachments_json = serde_json::json!([{
            "content_type": "forwardedMessageReference",
            "id": "9",
            "content": serde_json::json!({
                "originalMessageId": "9",
                "originalMessageContent": "<p>original words</p>",
            })
            .to_string(),
        }])
        .to_string();
        let now = Local.with_ymd_and_hms(2026, 12, 14, 18, 0, 0).unwrap();
        let source = source("chat", vec![forward], now, Clock::Hours24).unwrap();
        assert_eq!(source.messages[0].text, "FYI\noriginal words");
    }

    #[test]
    fn a_preview_keeps_a_few_paragraphs_and_a_picture_says_attachment() {
        assert_eq!(
            preview_text("one long line", 4),
            ("one long line".into(), 4)
        );
        assert_eq!(preview_text("a\nb\r\nc", 4), ("a\nb\nc".into(), 1));
        assert_eq!(preview_text("a\nb", 4), ("a\nb".into(), 2));
        assert_eq!(preview_text("a\nb\nc", 2), ("a\nb…".into(), 1));
        assert_eq!(preview_text("  ", 2), ("Attachment".into(), 2));
    }

    #[test]
    fn a_preview_never_takes_more_lines_than_its_limit() {
        for limit in [MULTI_PREVIEW_LINES, PREVIEW_LINES] {
            for paragraphs in 1..=6 {
                let text = vec!["a long paragraph"; paragraphs].join("\n");
                let (shown, each) = preview_text(&text, limit);
                let kept = shown.lines().count() as i32;
                // Each kept paragraph may wrap to `each` lines.
                assert!(
                    kept * each <= limit,
                    "{paragraphs} paragraphs in {limit} lines: {kept} of {each} lines"
                );
                assert!(each >= 1);
            }
        }
    }

    fn with_images(id: &str, minutes: i64, count: usize) -> MessageRecord {
        let html: String = (0..count)
            .map(|n| format!(r#"<img src="https://example.invalid/{id}/{n}.png">"#))
            .collect();
        record(id, minutes, &format!("<p>pictures</p>{html}"))
    }

    fn chat(records: &[MessageRecord]) -> Vec<Row> {
        let today = chrono::NaiveDate::from_ymd_opt(2026, 12, 14).unwrap();
        super::super::rows::chat_rows(records, Some("me"), today, Clock::Hours24)
    }

    fn message<'a>(rows: &'a [Row], id: &str) -> &'a MessageItem {
        messages(rows).find(|item| item.id == id).unwrap()
    }

    #[test]
    fn checking_adds_or_removes_and_stops_at_five() {
        let mut selection = Selection::starting_with("m1");
        assert!(selection.contains("m1"));
        assert!(selection.toggle("m2"));
        assert!(selection.toggle("m1"));
        assert_eq!((selection.len(), selection.contains("m1")), (1, false));
        for id in ["m3", "m4", "m5", "m6"] {
            assert!(selection.toggle(id));
        }
        assert!(!selection.toggle("m7"));
        assert_eq!(selection.len(), 5);
        // A checked one can still be taken out.
        assert!(selection.toggle("m6"));
    }

    #[test]
    fn checked_messages_go_oldest_first_and_their_pictures_count() {
        let rows = chat(&[
            record("m1", 1, "<p>one</p>"),
            with_images("m2", 2, 2),
            record("m3", 3, "<p>three</p>"),
        ]);
        let mut selection = Selection::starting_with("m3");
        selection.toggle("m1");
        selection.toggle("m2");
        assert_eq!(selection.ordered_ids(&rows), ["m1", "m2", "m3"]);
        assert_eq!(selection.image_count(&rows), 2);
    }

    #[test]
    fn checked_messages_deleted_or_gone_leave_the_count() {
        let rows = chat(&[
            record("m1", 1, "<p>one</p>"),
            with_images("pics", 2, 2),
            record("m3", 3, "<p>three</p>"),
        ]);
        let mut selection = Selection::starting_with("m1");
        selection.toggle("pics");
        selection.toggle("m3");
        selection.drop_gone(&rows);
        assert_eq!((selection.len(), selection.image_count(&rows)), (3, 2));
        // Later m3 vanished from the chat and the pictures were deleted.
        let mut deleted = with_images("pics", 2, 2);
        deleted.deleted = true;
        let rows = chat(&[record("m1", 1, "<p>one</p>"), deleted]);
        selection.drop_gone(&rows);
        assert_eq!((selection.len(), selection.image_count(&rows)), (1, 0));
        assert_eq!(selection.ordered_ids(&rows), ["m1"]);
        // A place freed by them can be taken again.
        assert!(selection.toggle("m3"));
    }

    #[test]
    fn what_cannot_be_checked_says_why_in_rusty_teams_words() {
        let mut deleted = record("gone", 0, "<p>gone</p>");
        deleted.deleted = true;
        let rows = chat(&[
            deleted,
            record("m1", 1, "<p>one</p>"),
            with_images("pics", 2, 3),
            record("m2", 3, "<p>two</p>"),
        ]);
        let selection = Selection::starting_with("m1");
        let reason = |id: &str, selection: &Selection, images: usize| {
            block_reason(Some(message(&rows, id)), selection, images)
        };
        assert_eq!(reason("m2", &selection, 0), None);
        assert_eq!(reason("gone", &selection, 0), Some(default_reason()));
        assert_eq!(block_reason(None, &selection, 0), Some(default_reason()));
        // Three pictures more than five checked already would be too many.
        assert_eq!(reason("pics", &selection, 2), None);
        assert_eq!(
            reason("pics", &selection, 3),
            Some("Messages with more than 5 images can't be forwarded.".to_owned())
        );
        let mut full = Selection::starting_with("m1");
        for id in ["a", "b", "c", "d"] {
            full.toggle(id);
        }
        assert_eq!(
            reason("m2", &full, 0),
            Some("You can only forward up to 5 messages at a time.".to_owned())
        );
        // A checked message stays free to uncheck, even with five.
        assert_eq!(reason("m1", &full, 0), None);
    }

    #[test]
    fn the_texts_are_rusty_teams_words() {
        assert_eq!(selected(2), "2 selected");
        assert_eq!(sent_to("Release planning"), "Forwarded to Release planning");
        assert_eq!(to("Release planning"), "To: Release planning");
        assert_eq!(not_forwarded("timed out"), "Not forwarded: timed out");
    }

    #[test]
    fn each_check_names_its_message() {
        assert_eq!(
            select_label("Ann Lee", "09:05"),
            "Select message from Ann Lee, 09:05"
        );
    }
}
