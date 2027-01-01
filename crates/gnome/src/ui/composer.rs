//! Message box at the bottom of a conversation. Enter sends, Shift+Enter starts a new line.
//! Format (Ctrl+Shift+X, as in Teams) shows the formatting bar; then Enter starts a new line
//! and Ctrl+Enter sends. The text is sent as Teams HTML (see `rich_text`).
//!
//! Above the box: the message you reply to (with Escape to cancel), or "Editing message" while
//! you change one of yours, and the files you attach. Files come from Attach, or are dropped on
//! the conversation. Pictures and copied files can be pasted too.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gdk, gio, glib};
use teams_core::MentionInput;

use super::Ctx;
use super::fun_picker::{self, FunPicker};
use super::paste::{self, Pasted};
use super::rich_text::{self, BULLET, Format};
use crate::attachment::Attachment;
use crate::backend::Body;
use crate::i18n::{gettext, tr, trn};

/// What Send hands over.
#[derive(Debug, Clone, Default)]
pub struct Outgoing {
    pub body: Body,
    /// The channel post whose thread this goes into.
    pub thread_root: Option<String>,
    /// The messages quoted above the text, in this order.
    pub quotes: Vec<String>,
    /// Your message that this text replaces.
    pub edit: Option<String>,
    pub files: Vec<Attachment>,
}

/// As many as Teams takes (Rusty Teams' `MAX_REPLIES`).
pub const MAX_QUOTES: usize = 5;

/// A message the next one quotes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Quote {
    pub id: String,
    pub author: String,
    pub preview: String,
}

/// Quotes one more message; one that is there already stays where it is. False when it is one too
/// many.
fn add_quote(quotes: &mut Vec<Quote>, quote: Quote) -> bool {
    if quotes.iter().any(|other| other.id == quote.id) {
        return true;
    }
    if quotes.len() >= MAX_QUOTES {
        return false;
    }
    quotes.push(quote);
    true
}

/// What the composer is doing besides a new message.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Mode {
    New,
    Reply {
        /// In a channel the post whose thread the text goes into, and its author.
        root: Option<(String, String)>,
        quotes: Vec<Quote>,
    },
    /// The text that was in the box before is put back when the edit ends.
    Edit {
        id: String,
        before: Body,
    },
}

/// Returns whether it took the message: only then is the box cleared.
type SendHandler = Box<dyn Fn(Outgoing) -> bool>;
type NoticeHandler = Box<dyn Fn(&str)>;
type TypingHandler = Box<dyn Fn()>;
/// Finds people for "@query" and hands them to the callback (at once, or after a search).
type MentionSource = Box<dyn Fn(String, Box<dyn Fn(Vec<MentionChoice>)>)>;

/// One entry of the "@" list: what goes in the message, and a line under the name.
#[derive(Debug, Clone, PartialEq)]
pub struct MentionChoice {
    pub input: MentionInput,
    pub detail: String,
}

impl MentionChoice {
    /// After Rusty Teams' list (`crates/app/src/views/composer/mentions.rs`): a person's job title
    /// or email, "Channel", "Team", "Tag". Someone who is not in the chat is marked: a mention
    /// does not reach them.
    pub fn of(candidate: &teams_core::MentionCandidate) -> MentionChoice {
        use teams_core::MentionCandidate;
        let detail = match candidate {
            MentionCandidate::Person(person) => {
                let about = person
                    .job_title
                    .clone()
                    .filter(|title| !title.trim().is_empty())
                    .or_else(|| person.mail.clone())
                    .unwrap_or_default();
                match (candidate.is_not_in_chat(), about.is_empty()) {
                    (false, _) => about,
                    (true, true) => gettext("Not in this chat"),
                    (true, false) => tr!("Not in this chat · {about}", about = about),
                }
            }
            MentionCandidate::Channel { .. } => gettext("Channel"),
            MentionCandidate::Team { .. } => gettext("Team"),
            MentionCandidate::Tag {
                member_count: Some(count),
                ..
            } => trn!(
                "Tag · {count} person",
                "Tag · {count} people",
                *count,
                count = count,
            ),
            MentionCandidate::Tag { .. } => gettext("Tag"),
            MentionCandidate::Everyone { .. } => gettext("Everyone in this chat"),
            MentionCandidate::Bot { description, .. } => description.clone().unwrap_or_default(),
        };
        MentionChoice {
            input: candidate.to_mention(),
            detail,
        }
    }
}

/// Suggestions shown for an "@" at most.
const MENTION_LIMIT: usize = 8;

pub struct Composer {
    me: std::rc::Weak<Composer>,
    pub widget: gtk::Box,
    view: gtk::TextView,
    placeholder: gtk::Label,
    context_bar: gtk::Revealer,
    context_title: gtk::Label,
    context_detail: gtk::Label,
    /// "Editing message", or whose thread a reply without a quote goes into.
    context_row: gtk::Box,
    /// One row for each quoted message.
    quotes_box: gtk::Box,
    files_box: gtk::FlowBox,
    attach_button: gtk::Button,
    gif_button: gtk::MenuButton,
    /// The GIF button's popover, where GIFs and stickers can go, and what loads their pictures.
    fun: RefCell<Option<(Rc<FunPicker>, Ctx)>>,
    voice_button: gtk::Button,
    schedule_button: gtk::Button,
    /// Messages can be scheduled here.
    schedulable: Cell<bool>,
    /// The message in the box is being scheduled.
    busy: Cell<bool>,
    /// "2 scheduled messages", above the box.
    pub waiting: gtk::Button,
    /// The buttons and the message box, hidden while a voice message is recorded.
    input: gtk::Box,
    pub recorder: Rc<super::voice::Recorder>,
    send_button: gtk::Button,
    mode: RefCell<Mode>,
    files: RefCell<Vec<Attachment>>,
    /// Files and pictures can go from here.
    attachable: Cell<bool>,
    /// Pictures being read from the clipboard: Send waits for them.
    pasting: Cell<u32>,
    /// Another conversation took the box: what is still being read was not meant for it.
    paste_serial: Cell<u32>,
    /// The next paste is the text view's own.
    paste_text: Cell<bool>,
    on_notice: RefCell<Option<NoticeHandler>>,
    /// Text set by the program, not typed: no typing signal.
    quiet: Cell<bool>,
    on_send: RefCell<Option<SendHandler>>,
    on_typing: RefCell<Option<TypingHandler>>,
    on_edit_ended: RefCell<Option<TypingHandler>>,
    format_toggle: gtk::ToggleButton,
    format_buttons: Vec<(Format, gtk::ToggleButton)>,
    /// The buttons are being set to the text's formats: not a click.
    syncing: Cell<bool>,
    /// Formats chosen with nothing selected: the next typed text gets them.
    pending: RefCell<Option<Vec<Format>>>,
    /// Where the last insertion went (offset, characters), to format it once it is in.
    inserted: Cell<Option<(i32, i32)>>,
    /// Link addresses by their tag's name.
    links: RefCell<HashMap<String, String>>,
    /// The person each mention tag names, by the tag's name.
    mentions: RefCell<HashMap<String, MentionInput>>,
    /// An empty last line that is quoted: it has no text to hold the tag, so the text typed
    /// there is quoted when it comes.
    pending_quote: Cell<Option<i32>>,
    mention_popover: gtk::Popover,
    mention_list: gtk::ListBox,
    mention_source: RefCell<Option<MentionSource>>,
    /// The "@" being typed: its offset and the text after it.
    mention_query: RefCell<Option<(i32, String)>>,
    mention_results: RefCell<Vec<MentionChoice>>,
    /// Counts queries, so a late answer to an older one is dropped.
    mention_serial: Cell<u32>,
}

/// The name of a button whose label is a sign ("</>"), which a screen reader would say.
fn name_button(button: &impl IsA<gtk::Accessible>, name: &str) {
    // GTK names a button after its label, before any name of its own.
    button.reset_relation(gtk::AccessibleRelation::LabelledBy);
    button.update_property(&[gtk::accessible::Property::Label(name)]);
}

impl Composer {
    pub fn new() -> Rc<Composer> {
        let view = gtk::TextView::builder()
            .wrap_mode(gtk::WrapMode::WordChar)
            .accepts_tab(false)
            .top_margin(9)
            .bottom_margin(9)
            .left_margin(12)
            .right_margin(12)
            .css_classes(["composer-text"])
            .build();
        view.update_property(&[gtk::accessible::Property::Label(&gettext("Message"))]);
        rich_text::install_tags(&view.buffer());
        let placeholder = gtk::Label::builder()
            .label(gettext("Type a message"))
            .xalign(0.0)
            .valign(gtk::Align::Start)
            .margin_top(9)
            .margin_start(14)
            .margin_end(14)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .can_target(false)
            .css_classes(["dimmed"])
            .build();
        // External: a vertical scrollbar's minimum height would make the empty box two lines tall.
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vscrollbar_policy(gtk::PolicyType::External)
            .propagate_natural_height(true)
            .max_content_height(180)
            .hexpand(true)
            .child(&view)
            .build();
        let field = gtk::Overlay::builder()
            .child(&scroller)
            .css_classes(["composer-field"])
            .hexpand(true)
            .build();
        field.add_overlay(&placeholder);
        let attach_button = gtk::Button::builder()
            .icon_name("mail-attachment-symbolic")
            .tooltip_text(gettext("Attach"))
            .valign(gtk::Align::End)
            .css_classes(["circular", "flat"])
            .build();
        let send_button = gtk::Button::builder()
            .icon_name(format!("{}-send-symbolic", crate::APP_ID))
            .tooltip_text(gettext("Send"))
            .valign(gtk::Align::End)
            .sensitive(false)
            .css_classes(["circular", "suggested-action"])
            .build();
        let emoji_chooser = gtk::EmojiChooser::new();
        let emoji_button = gtk::MenuButton::builder()
            .icon_name("face-smile-symbolic")
            .tooltip_text(gettext("Emoji"))
            .valign(gtk::Align::End)
            .direction(gtk::ArrowType::Up)
            .popover(&emoji_chooser)
            .css_classes(["circular", "flat"])
            .build();
        let gif_button = gtk::MenuButton::builder()
            // A label of the button's own would come with an arrow.
            .child(&gtk::Label::new(Some("GIF")))
            .tooltip_text(gettext("Add a GIF or Sticker"))
            .valign(gtk::Align::End)
            .direction(gtk::ArrowType::Up)
            .visible(false)
            .css_classes(["circular", "flat", "gif-button"])
            .build();
        let format_toggle = gtk::ToggleButton::builder()
            .icon_name("format-text-rich-symbolic")
            .tooltip_text(gettext("Format (Ctrl+Shift+X)"))
            .valign(gtk::Align::End)
            .css_classes(["circular", "flat"])
            .build();
        // Wraps onto a second line in a narrow window instead of widening it.
        let format_row = adw::WrapBox::builder()
            .child_spacing(2)
            .line_spacing(2)
            .margin_bottom(6)
            .build();
        let mut format_buttons = Vec::new();
        for (format, icon, tooltip) in [
            (
                Format::Bold,
                "format-text-bold-symbolic",
                gettext("Bold (Ctrl+B)"),
            ),
            (
                Format::Italic,
                "format-text-italic-symbolic",
                gettext("Italic (Ctrl+I)"),
            ),
            (
                Format::Underline,
                "format-text-underline-symbolic",
                gettext("Underline (Ctrl+U)"),
            ),
            (
                Format::Strike,
                "format-text-strikethrough-symbolic",
                gettext("Strikethrough"),
            ),
        ] {
            let button = gtk::ToggleButton::builder()
                .icon_name(icon)
                .tooltip_text(tooltip)
                .css_classes(["flat"])
                .build();
            format_row.append(&button);
            format_buttons.push((format, button));
        }
        let code = gtk::ToggleButton::builder()
            .label("</>")
            .tooltip_text(gettext("Code"))
            .css_classes(["flat"])
            .build();
        name_button(&code, &gettext("Code"));
        format_row.append(&code);
        format_buttons.push((Format::Code, code));
        format_row.append(&gtk::Separator::new(gtk::Orientation::Vertical));
        let line_button = |icon: Option<&str>, label: &str, tooltip: &str| {
            let button = gtk::Button::builder()
                .tooltip_text(tooltip)
                .css_classes(["flat"])
                .build();
            match icon {
                Some(icon) => button.set_icon_name(icon),
                None => {
                    button.set_label(label);
                    name_button(&button, tooltip);
                }
            }
            format_row.append(&button);
            button
        };
        let bullets = line_button(
            Some("view-list-bullet-symbolic"),
            "",
            &gettext("Bulleted List"),
        );
        let numbers = line_button(
            Some("view-list-ordered-symbolic"),
            "",
            &gettext("Numbered List"),
        );
        let quote = line_button(None, "\u{275D}", &gettext("Quote"));
        let link = line_button(Some("insert-link-symbolic"), "", &gettext("Insert Link"));
        let format_bar = gtk::Revealer::builder()
            .child(&format_row)
            .transition_type(gtk::RevealerTransitionType::SlideUp)
            .build();
        format_toggle
            .bind_property("active", &format_bar, "reveal-child")
            .sync_create()
            .build();
        let input = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        input.append(&format_toggle);
        input.append(&attach_button);
        input.append(&emoji_button);
        input.append(&gif_button);
        let voice_button = gtk::Button::builder()
            .icon_name("audio-input-microphone-symbolic")
            .tooltip_text(gettext("Record a Voice Message"))
            .valign(gtk::Align::End)
            .visible(false)
            .css_classes(["flat", "circular"])
            .build();
        let recorder = super::voice::Recorder::new();
        input.append(&voice_button);
        input.append(&field);
        let schedule_button = gtk::Button::builder()
            .icon_name("alarm-symbolic")
            .tooltip_text(gettext("Schedule Send"))
            .valign(gtk::Align::End)
            .visible(false)
            .css_classes(["flat", "circular"])
            .build();
        let waiting = gtk::Button::builder()
            .halign(gtk::Align::Start)
            .visible(false)
            .css_classes(["flat", "caption"])
            .build();
        input.append(&schedule_button);
        input.append(&send_button);

        let context_title = gtk::Label::builder()
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .css_classes(["caption-heading"])
            .build();
        let context_detail = gtk::Label::builder()
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .css_classes(["caption", "dimmed"])
            .build();
        let context_text = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .hexpand(true)
            .valign(gtk::Align::Center)
            .build();
        context_text.append(&context_title);
        context_text.append(&context_detail);
        let cancel = gtk::Button::builder()
            .icon_name("window-close-symbolic")
            .tooltip_text(gettext("Cancel"))
            .valign(gtk::Align::Center)
            .css_classes(["flat", "circular"])
            .build();
        let context_row = gtk::Box::builder()
            .spacing(6)
            .margin_bottom(6)
            .css_classes(["composer-context"])
            .build();
        context_row.append(&context_text);
        context_row.append(&cancel);
        let quotes_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .visible(false)
            .build();
        let context = gtk::Box::new(gtk::Orientation::Vertical, 0);
        context.append(&quotes_box);
        context.append(&context_row);
        let context_bar = gtk::Revealer::builder()
            .child(&context)
            .transition_type(gtk::RevealerTransitionType::SlideUp)
            .build();
        let files_box = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .max_children_per_line(4)
            .column_spacing(6)
            .row_spacing(6)
            .margin_bottom(6)
            .visible(false)
            .build();

        let widget = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .margin_top(6)
            .margin_bottom(12)
            .margin_start(12)
            .margin_end(12)
            .build();
        widget.append(&context_bar);
        widget.append(&files_box);
        widget.append(&format_bar);
        widget.append(&waiting);
        widget.append(&input);
        widget.append(&recorder.widget);
        // As wide as the messages above it (`Conversation`'s clamp).
        let clamp = adw::Clamp::builder()
            .maximum_size(960)
            .tightening_threshold(600)
            .child(&widget)
            .build();
        let outer = gtk::Box::new(gtk::Orientation::Vertical, 0);
        outer.append(&clamp);
        // The people an "@" may name; the box keeps the keyboard (arrows, Enter, Escape).
        let mention_list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::Single)
            .can_focus(false)
            .build();
        let mention_popover = gtk::Popover::builder()
            .child(&mention_list)
            .autohide(false)
            .has_arrow(false)
            .can_focus(false)
            .position(gtk::PositionType::Top)
            .build();
        mention_popover.set_parent(&outer);

        let composer = Rc::new_cyclic(|me| Composer {
            me: me.clone(),
            widget: outer,
            view,
            placeholder,
            context_bar,
            context_title,
            context_detail,
            context_row,
            quotes_box,
            files_box,
            attach_button,
            gif_button,
            fun: RefCell::default(),
            voice_button,
            schedule_button,
            schedulable: Cell::new(false),
            busy: Cell::new(false),
            waiting: waiting.clone(),
            input: input.clone(),
            recorder,
            send_button,
            mode: RefCell::new(Mode::New),
            files: RefCell::default(),
            quiet: Cell::new(false),
            attachable: Cell::new(true),
            pasting: Cell::default(),
            paste_serial: Cell::default(),
            paste_text: Cell::default(),
            on_notice: RefCell::default(),
            on_send: RefCell::default(),
            on_typing: RefCell::default(),
            on_edit_ended: RefCell::default(),
            format_toggle,
            format_buttons,
            syncing: Cell::new(false),
            pending: RefCell::default(),
            inserted: Cell::new(None),
            links: RefCell::default(),
            mentions: RefCell::default(),
            pending_quote: Cell::new(None),
            mention_popover,
            mention_list,
            mention_source: RefCell::default(),
            mention_query: RefCell::default(),
            mention_results: RefCell::default(),
            mention_serial: Cell::new(0),
        });
        let weak = Rc::downgrade(&composer);
        composer.mention_list.connect_row_activated(move |_, row| {
            if let Some(composer) = weak.upgrade() {
                composer.pick_mention(row.index());
            }
        });

        for (format, button) in &composer.format_buttons {
            let (weak, format) = (Rc::downgrade(&composer), *format);
            button.connect_toggled(move |_| {
                if let Some(composer) = weak.upgrade()
                    && !composer.syncing.get()
                {
                    composer.toggle_format(format);
                }
            });
        }
        // Typing goes on in the box after Format is switched.
        let weak = Rc::downgrade(&composer);
        composer.format_toggle.connect_toggled(move |_| {
            if let Some(composer) = weak.upgrade() {
                composer.view.grab_focus();
                if matches!(*composer.mode.borrow(), Mode::Edit { .. }) {
                    composer.context_detail.set_label(&composer.edit_hint());
                }
            }
        });
        let weak = Rc::downgrade(&composer);
        bullets.connect_clicked(move |_| {
            if let Some(composer) = weak.upgrade() {
                composer.toggle_list(false);
            }
        });
        let weak = Rc::downgrade(&composer);
        numbers.connect_clicked(move |_| {
            if let Some(composer) = weak.upgrade() {
                composer.toggle_list(true);
            }
        });
        let weak = Rc::downgrade(&composer);
        quote.connect_clicked(move |_| {
            if let Some(composer) = weak.upgrade() {
                composer.toggle_quote();
            }
        });
        let weak = Rc::downgrade(&composer);
        link.connect_clicked(move |_| {
            if let Some(composer) = weak.upgrade() {
                composer.ask_link();
            }
        });
        let weak = Rc::downgrade(&composer);
        composer
            .view
            .buffer()
            .connect_insert_text(move |_, iter, text| {
                if let Some(composer) = weak.upgrade() {
                    composer
                        .inserted
                        .set(Some((iter.offset(), text.chars().count() as i32)));
                }
            });
        let weak = Rc::downgrade(&composer);
        composer.view.buffer().connect_mark_set(move |_, _, mark| {
            let moved = matches!(mark.name().as_deref(), Some("insert" | "selection_bound"));
            if moved && let Some(composer) = weak.upgrade() {
                composer.sync_format_buttons();
                composer.leave_mention();
            }
        });

        let weak = Rc::downgrade(&composer);
        composer.view.buffer().connect_changed(move |buffer| {
            if let Some(composer) = weak.upgrade() {
                composer.format_inserted();
                if !composer.quiet.get() {
                    rich_text::prune_mentions(buffer, &composer.mentions);
                    composer.find_mention();
                }
                composer.placeholder.set_visible(buffer.char_count() == 0);
                composer.update_send();
                let editing = matches!(*composer.mode.borrow(), Mode::Edit { .. });
                if !composer.quiet.get()
                    && !editing
                    && buffer.char_count() > 0
                    && let Some(typing) = composer.on_typing.borrow().as_ref()
                {
                    typing();
                }
            }
        });
        let weak = Rc::downgrade(&composer);
        composer.send_button.connect_clicked(move |_| {
            if let Some(composer) = weak.upgrade() {
                composer.submit();
            }
        });
        let weak = Rc::downgrade(&composer);
        emoji_chooser.connect_emoji_picked(move |_, emoji| {
            if let Some(composer) = weak.upgrade() {
                composer.view.buffer().insert_at_cursor(emoji);
                composer.view.grab_focus();
            }
        });
        let weak = Rc::downgrade(&composer);
        composer.attach_button.connect_clicked(move |button| {
            if let Some(composer) = weak.upgrade() {
                composer.choose_files(button);
            }
        });
        let weak = Rc::downgrade(&composer);
        cancel.connect_clicked(move |_| {
            if let Some(composer) = weak.upgrade() {
                composer.cancel();
            }
        });
        let weak = Rc::downgrade(&composer);
        composer.view.connect_paste_clipboard(move |view| {
            if let Some(composer) = weak.upgrade()
                && composer.paste()
            {
                view.stop_signal_emission_by_name("paste-clipboard");
            }
        });
        let menu = gtk::GestureClick::builder()
            .button(gdk::BUTTON_SECONDARY)
            .propagation_phase(gtk::PropagationPhase::Capture)
            .build();
        let weak = Rc::downgrade(&composer);
        menu.connect_pressed(move |_, _, _, _| {
            if let Some(composer) = weak.upgrade() {
                composer.offer_paste();
            }
        });
        composer.view.add_controller(menu);
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(&composer);
        keys.connect_key_pressed(move |_, key, _, state| {
            let Some(composer) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            if composer.mention_popover.is_visible() {
                let rows = composer.mention_results.borrow().len() as i32;
                let selected = composer
                    .mention_list
                    .selected_row()
                    .map_or(0, |row| row.index());
                let step = match key {
                    gdk::Key::Down => Some(1),
                    gdk::Key::Up => Some(-1),
                    _ => None,
                };
                if let Some(step) = step {
                    let index = (selected + step).rem_euclid(rows.max(1));
                    let row = composer.mention_list.row_at_index(index);
                    composer.mention_list.select_row(row.as_ref());
                    return glib::Propagation::Stop;
                }
                if matches!(key, gdk::Key::Return | gdk::Key::KP_Enter | gdk::Key::Tab) {
                    composer.pick_mention(selected);
                    return glib::Propagation::Stop;
                }
                if key == gdk::Key::Escape {
                    composer.hide_mentions();
                    return glib::Propagation::Stop;
                }
            }
            let control = state.contains(gdk::ModifierType::CONTROL_MASK);
            let shift = state.contains(gdk::ModifierType::SHIFT_MASK);
            if key == gdk::Key::Menu || (shift && key == gdk::Key::F10) {
                composer.offer_paste();
            }
            let format = match key.to_lower() {
                gdk::Key::b if control && !shift => Some(Format::Bold),
                gdk::Key::i if control && !shift => Some(Format::Italic),
                gdk::Key::u if control && !shift => Some(Format::Underline),
                _ => None,
            };
            if let Some(format) = format {
                composer.toggle_format(format);
                return glib::Propagation::Stop;
            }
            if control && shift && key.to_lower() == gdk::Key::x {
                let shown = composer.format_toggle.is_active();
                composer.format_toggle.set_active(!shown);
                return glib::Propagation::Stop;
            }
            let plain = !state.intersects(
                gdk::ModifierType::SHIFT_MASK
                    | gdk::ModifierType::CONTROL_MASK
                    | gdk::ModifierType::ALT_MASK,
            );
            if key == gdk::Key::BackSpace && plain && composer.remove_marker() {
                return glib::Propagation::Stop;
            }
            let enter = matches!(key, gdk::Key::Return | gdk::Key::KP_Enter);
            // With the formatting bar Enter starts a new line and Ctrl+Enter sends, as in Teams.
            let send = if composer.format_toggle.is_active() {
                control
            } else {
                !state.intersects(
                    gdk::ModifierType::SHIFT_MASK
                        | gdk::ModifierType::CONTROL_MASK
                        | gdk::ModifierType::ALT_MASK,
                )
            };
            if enter && send {
                composer.submit();
                return glib::Propagation::Stop;
            }
            if key == gdk::Key::Escape && *composer.mode.borrow() != Mode::New {
                composer.cancel();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        composer.view.add_controller(keys);
        composer
    }

    pub fn connect_send(&self, handler: impl Fn(Outgoing) -> bool + 'static) {
        *self.on_send.borrow_mut() = Some(Box::new(handler));
    }

    /// The text box took the focus.
    pub fn connect_focused(&self, handler: impl Fn() + 'static) {
        let focus = gtk::EventControllerFocus::new();
        focus.connect_enter(move |_| handler());
        self.view.add_controller(focus);
    }

    /// Called as you type a new message (not while editing).
    pub fn connect_typing(&self, handler: impl Fn() + 'static) {
        *self.on_typing.borrow_mut() = Some(Box::new(handler));
    }

    /// Called with what to tell about a paste that failed.
    pub fn connect_notice(&self, handler: impl Fn(&str) + 'static) {
        *self.on_notice.borrow_mut() = Some(Box::new(handler));
    }

    /// Called once an edit is over and the box has again what was in it before.
    pub fn connect_edit_ended(&self, handler: impl Fn() + 'static) {
        *self.on_edit_ended.borrow_mut() = Some(Box::new(handler));
    }

    fn edit_ended(&self) {
        if let Some(handler) = self.on_edit_ended.borrow().as_ref() {
            handler();
        }
    }

    fn update_send(&self) {
        // A list marker alone is not a message.
        let has_text = self.text().lines().any(|line| {
            let marker = rich_text::marker_len(line);
            !line
                .chars()
                .skip(marker)
                .collect::<String>()
                .trim()
                .is_empty()
        });
        let ready = match *self.mode.borrow() {
            // An edit may not empty the message: Delete is for that.
            Mode::Edit { .. } => has_text,
            _ => has_text || !self.files.borrow().is_empty(),
        };
        let busy = self.busy.get() || self.pasting.get() > 0;
        self.send_button.set_sensitive(ready && !busy);
        self.schedule_button.set_sensitive(!busy);
        // Only new text: a reply's quote and files are not taken along.
        self.schedule_button.set_visible(
            self.schedulable.get()
                && has_text
                && matches!(*self.mode.borrow(), Mode::New)
                && self.files.borrow().is_empty(),
        );
    }

    fn submit(&self) {
        if !self.send_button.is_sensitive() {
            return;
        }
        let mode = self.mode.borrow().clone();
        let editing = matches!(mode, Mode::Edit { .. });
        let outgoing = Outgoing {
            body: self.body(),
            thread_root: match &mode {
                Mode::Reply { root, .. } => root.as_ref().map(|(id, _)| id.clone()),
                _ => None,
            },
            quotes: match &mode {
                Mode::Reply { quotes, .. } => quotes.iter().map(|quote| quote.id.clone()).collect(),
                _ => Vec::new(),
            },
            edit: match &mode {
                Mode::Edit { id, .. } => Some(id.clone()),
                _ => None,
            },
            // Files attached before an edit wait for the next message.
            files: if editing {
                Vec::new()
            } else {
                self.files.borrow().clone()
            },
        };
        let taken = self
            .on_send
            .borrow()
            .as_ref()
            .is_some_and(|handler| handler(outgoing));
        if !taken {
            return;
        }
        if !editing {
            self.files.borrow_mut().clear();
        }
        let after = match mode {
            Mode::Edit { before, .. } => before,
            _ => Body::default(),
        };
        self.set_mode(Mode::New);
        self.set_body(&after);
        self.draw_files();
        if editing {
            self.edit_ended();
        }
    }

    /// Ends a reply or an edit; an edit puts back what was in the box before.
    fn cancel(&self) {
        let editing = self.is_editing();
        let mode = self.mode.replace(Mode::New);
        if let Mode::Edit { before, .. } = mode {
            self.set_body(&before);
        }
        self.set_mode(Mode::New);
        if editing {
            self.edit_ended();
        }
    }

    fn set_mode(&self, mode: Mode) {
        let editing = matches!(mode, Mode::Edit { .. });
        if let Mode::Reply { root, quotes } = &mode {
            self.draw_quotes(quotes);
            if let Some((_, author)) = root {
                self.context_title
                    .set_label(&tr!("Replying to {author}", author = author));
                self.context_detail.set_visible(false);
            }
        }
        // While the bar closes it keeps what it showed.
        if mode != Mode::New {
            let quoting = matches!(&mode, Mode::Reply { quotes, .. } if !quotes.is_empty());
            self.quotes_box.set_visible(quoting);
            self.context_row.set_visible(!quoting);
        }
        self.context_bar.set_reveal_child(mode != Mode::New);
        self.attach_button.set_sensitive(!editing);
        self.gif_button.set_sensitive(!editing);
        // A voice message takes no quote along.
        self.voice_button.set_sensitive(mode == Mode::New);
        self.files_box
            .set_visible(!editing && !self.files.borrow().is_empty());
        *self.mode.borrow_mut() = mode;
        self.update_send();
    }

    pub fn text(&self) -> String {
        let buffer = self.view.buffer();
        buffer
            .text(&buffer.start_iter(), &buffer.end_iter(), false)
            .to_string()
    }

    /// What the box holds, formatted, with its mentions.
    pub fn body(&self) -> Body {
        rich_text::read(
            &self.view.buffer(),
            &self.links.borrow(),
            &self.mentions.borrow(),
            matches!(*self.mode.borrow(), Mode::Edit { .. }),
        )
    }

    /// Puts a message in the box, formatting and mentions included.
    pub fn set_body(&self, body: &Body) {
        self.hide_mentions();
        let buffer = self.view.buffer();
        self.quiet.set(true);
        buffer.set_text("");
        rich_text::forget(&buffer, &self.links, &self.mentions);
        rich_text::write(&buffer, body, &self.links, &self.mentions);
        self.quiet.set(false);
        self.pending.replace(None);
        self.pending_quote.set(None);
    }

    /// What to keep as the conversation's draft: while editing, what was in the box before.
    pub fn draft_body(&self) -> Body {
        match &*self.mode.borrow() {
            Mode::Edit { before, .. } => before.clone(),
            _ => self.body(),
        }
    }

    pub fn is_editing(&self) -> bool {
        matches!(*self.mode.borrow(), Mode::Edit { .. })
    }

    /// The messages a reply quotes.
    pub fn quoted(&self) -> Vec<String> {
        match &*self.mode.borrow() {
            Mode::Reply { quotes, .. } => quotes.iter().map(|quote| quote.id.clone()).collect(),
            _ => Vec::new(),
        }
    }

    /// The text stays, and answers nothing.
    pub fn end_reply(&self) {
        if matches!(*self.mode.borrow(), Mode::Reply { .. }) {
            self.set_mode(Mode::New);
        }
    }

    /// The channel post whose thread a reply goes into.
    pub fn thread_root(&self) -> Option<String> {
        match &*self.mode.borrow() {
            Mode::Reply { root, .. } => root.as_ref().map(|(id, _)| id.clone()),
            _ => None,
        }
    }

    pub fn set_text(&self, text: &str) {
        self.quiet.set(true);
        self.view.buffer().set_text(text);
        self.quiet.set(false);
    }

    pub fn set_placeholder(&self, text: &str) {
        self.placeholder.set_label(text);
        self.view
            .update_property(&[gtk::accessible::Property::Label(text)]);
    }

    /// Back to a new message: no reply, no edit, no files. For another conversation.
    pub fn reset(&self) {
        self.paste_serial
            .set(self.paste_serial.get().wrapping_add(1));
        self.pasting.set(0);
        self.hide_mentions();
        if let Mode::Edit { before, .. } = self.mode.replace(Mode::New) {
            self.set_body(&before);
        }
        self.files.borrow_mut().clear();
        self.draw_files();
        self.set_mode(Mode::New);
    }

    /// An unsent message waits behind the edit for its end. Whether there was room for its text.
    pub fn put_behind_edit(&self, body: &Body, files: Vec<Attachment>) -> bool {
        self.attach(files);
        match &mut *self.mode.borrow_mut() {
            Mode::Edit { before, .. } if before.is_empty() => {
                *before = body.clone();
                true
            }
            _ => false,
        }
    }

    /// `body` went out another way: it leaves the box, also the one waiting behind an edit. What
    /// was typed or attached since stays.
    pub fn clear_sent(&self, body: &Body) {
        if let Mode::Edit { before, .. } = &mut *self.mode.borrow_mut() {
            if before == body {
                *before = Body::default();
            }
            return;
        }
        if self.body() == *body {
            self.set_body(&Body::default());
        }
    }

    /// The next send goes into the thread of this channel post: `(id, author)`.
    pub fn set_reply(&self, root: (String, String)) {
        self.end_edit();
        self.set_mode(Mode::Reply {
            root: Some(root),
            quotes: Vec::new(),
        });
        self.focus();
    }

    /// The next send quotes this message too. In a channel all quotes are of one thread, so a
    /// message of another one starts anew. False when there are as many as Teams takes.
    pub fn quote(&self, root: Option<(String, String)>, quote: Quote) -> bool {
        self.end_edit();
        let id = |root: &Option<(String, String)>| root.as_ref().map(|(id, _)| id.clone());
        let mut quotes = match &*self.mode.borrow() {
            Mode::Reply { root: old, quotes } if id(old) == id(&root) => quotes.clone(),
            _ => Vec::new(),
        };
        let added = add_quote(&mut quotes, quote);
        self.set_mode(Mode::Reply { root, quotes });
        self.focus();
        added
    }

    /// Drops one quote and keeps the text; a channel reply still goes into its thread.
    fn drop_quote(&self, id: &str) {
        let mode = match &*self.mode.borrow() {
            Mode::Reply { root, quotes } => {
                let mut quotes = quotes.clone();
                quotes.retain(|quote| quote.id != id);
                if quotes.is_empty() && root.is_none() {
                    Mode::New
                } else {
                    Mode::Reply {
                        root: root.clone(),
                        quotes,
                    }
                }
            }
            _ => return,
        };
        self.set_mode(mode);
        self.focus();
    }

    /// An edit makes way, and what was in the box before it comes back.
    fn end_edit(&self) {
        if !self.is_editing() {
            return;
        }
        if let Mode::Edit { before, .. } = self.mode.replace(Mode::New) {
            self.set_body(&before);
        }
        self.edit_ended();
    }

    fn draw_quotes(&self, quotes: &[Quote]) {
        while let Some(child) = self.quotes_box.first_child() {
            self.quotes_box.remove(&child);
        }
        for quote in quotes {
            let text = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .hexpand(true)
                .valign(gtk::Align::Center)
                .build();
            let label = |text: &str, classes: &[&str]| {
                gtk::Label::builder()
                    .label(text)
                    .xalign(0.0)
                    .ellipsize(gtk::pango::EllipsizeMode::End)
                    .css_classes(classes.to_vec())
                    .build()
            };
            text.append(&label(
                &tr!("Replying to {author}", author = quote.author),
                &["caption-heading"],
            ));
            if !quote.preview.trim().is_empty() {
                let preview = crate::format::one_line(&quote.preview);
                text.append(&label(&preview, &["caption", "dimmed"]));
            }
            let remove = gtk::Button::builder()
                .icon_name("window-close-symbolic")
                .tooltip_text(gettext("Remove Quote"))
                .valign(gtk::Align::Center)
                .css_classes(["flat", "circular"])
                .build();
            let row = gtk::Box::builder()
                .spacing(6)
                .margin_bottom(6)
                .css_classes(["composer-context"])
                .build();
            row.append(&text);
            row.append(&remove);
            let weak = self.me.clone();
            let id = quote.id.clone();
            remove.connect_clicked(move |_| {
                let (weak, id) = (weak.clone(), id.clone());
                // The row goes with its quote: not while its button still tells of the click.
                glib::idle_add_local_once(move || {
                    if let Some(composer) = weak.upgrade() {
                        composer.drop_quote(&id);
                    }
                });
            });
            self.quotes_box.append(&row);
        }
    }

    /// Puts your message in the box to change it; Send saves.
    pub fn edit(&self, id: String, body: &Body) {
        let before = match self.mode.replace(Mode::New) {
            Mode::Edit { before, .. } => before,
            _ => self.body(),
        };
        self.context_title.set_label(&gettext("Editing message"));
        self.context_detail.set_label(&self.edit_hint());
        self.context_detail.set_visible(true);
        self.set_mode(Mode::Edit { id, before });
        self.set_body(body);
        self.focus();
        let buffer = self.view.buffer();
        buffer.place_cursor(&buffer.end_iter());
    }

    /// Formats text just typed or pasted: it takes the formats chosen for it, or those of the
    /// character before it, never a mention or link it touches. A new line stays in a quote and
    /// continues a list.
    fn format_inserted(self: &Rc<Self>) {
        let Some((start, length)) = self.inserted.take() else {
            return;
        };
        if self.quiet.get() {
            return;
        }
        let buffer = self.view.buffer();
        let from = buffer.iter_at_offset(start);
        let to = buffer.iter_at_offset(start + length);
        let formats = self.pending.take().unwrap_or_else(|| {
            let mut before = from;
            if from.starts_line() || !before.backward_char() {
                Vec::new()
            } else {
                rich_text::formats_at(&before)
            }
        });
        for format in Format::ALL {
            if formats.contains(&format) {
                buffer.apply_tag_by_name(format.tag(), &from, &to);
            } else {
                buffer.remove_tag_by_name(format.tag(), &from, &to);
            }
        }
        for name in self
            .mentions
            .borrow()
            .keys()
            .chain(self.links.borrow().keys())
        {
            buffer.remove_tag_by_name(name, &from, &to);
        }
        // Quote belongs to the line: text typed in a quoted line is quoted, wherever in it, and
        // a new line in a quote stays in it.
        let line = from.line();
        let mut before = from;
        let line_start = buffer.iter_at_line(line);
        let quoted = self.pending_quote.take() == Some(line)
            || (!from.starts_line() && before.backward_char() && rich_text::is_quoted(&before))
            || (!to.is_end() && rich_text::is_quoted(&to))
            || line_start.is_some_and(|start| start != from && rich_text::is_quoted(&start));
        if quoted {
            for index in line..=to.line() {
                rich_text::tag_line(&buffer, rich_text::QUOTE, index);
            }
            let last = buffer.line_count() - 1;
            if to.line() == last && self.line_text(last).is_empty() {
                self.pending_quote.set(Some(last));
            }
        }
        let text = buffer.text(&from, &to, false);
        if text == "\n" {
            // After this change has finished: the buffer must not change inside its signal.
            let weak = Rc::downgrade(self);
            glib::idle_add_local_once(move || {
                if let Some(composer) = weak.upgrade() {
                    composer.continue_list(line);
                }
            });
        }
    }

    fn line_text(&self, line: i32) -> String {
        let buffer = self.view.buffer();
        let Some(start) = buffer.iter_at_line(line) else {
            return String::new();
        };
        let mut end = start;
        if !end.ends_line() {
            end.forward_to_line_end();
        }
        buffer.text(&start, &end, false).to_string()
    }

    /// Enter in a list: the next item, or the end of the list after an empty one (as Teams).
    fn continue_list(&self, line: i32) {
        let text = self.line_text(line);
        let marker = rich_text::marker_len(&text);
        if marker == 0 {
            return;
        }
        let buffer = self.view.buffer();
        self.quiet.set(true);
        if text.chars().skip(marker).all(char::is_whitespace) {
            if let (Some(mut start), Some(mut next)) =
                (buffer.iter_at_line(line), buffer.iter_at_line(line + 1))
            {
                buffer.delete(&mut start, &mut next);
            }
        } else if let Some(mut next) = buffer.iter_at_line(line + 1) {
            let marker = match rich_text::numbered_marker(&text) {
                Some((number, _)) => format!("{}. ", number + 1),
                None => BULLET.to_owned(),
            };
            buffer.insert(&mut next, &marker);
        }
        self.quiet.set(false);
    }

    /// Backspace right after a list marker removes the marker. True when it did.
    fn remove_marker(&self) -> bool {
        let buffer = self.view.buffer();
        if buffer.has_selection() {
            return false;
        }
        let cursor = buffer.iter_at_mark(&buffer.get_insert());
        let marker = rich_text::marker_len(&self.line_text(cursor.line()));
        if marker == 0 || cursor.line_offset() != marker as i32 {
            return false;
        }
        let Some(mut start) = buffer.iter_at_line(cursor.line()) else {
            return false;
        };
        let mut end = cursor;
        self.quiet.set(true);
        buffer.delete(&mut start, &mut end);
        self.quiet.set(false);
        true
    }

    /// The formats at the cursor: those of the character before it.
    fn formats_at_cursor(&self) -> Vec<Format> {
        let buffer = self.view.buffer();
        if let Some((start, _)) = buffer.selection_bounds() {
            return rich_text::formats_at(&start);
        }
        let mut before = buffer.iter_at_mark(&buffer.get_insert());
        if before.starts_line() || !before.backward_char() {
            return Vec::new();
        }
        rich_text::formats_at(&before)
    }

    /// Bold and the like: on the selection, or for the text typed next.
    fn toggle_format(&self, format: Format) {
        let buffer = self.view.buffer();
        if let Some((start, end)) = buffer.selection_bounds() {
            let mut at = start;
            let mut everywhere = true;
            while at.offset() < end.offset() {
                if !rich_text::formats_at(&at).contains(&format) {
                    everywhere = false;
                    break;
                }
                at.forward_char();
            }
            if everywhere {
                buffer.remove_tag_by_name(format.tag(), &start, &end);
            } else {
                buffer.apply_tag_by_name(format.tag(), &start, &end);
            }
        } else {
            let mut formats = self
                .pending
                .borrow()
                .clone()
                .unwrap_or_else(|| self.formats_at_cursor());
            match formats.iter().position(|chosen| *chosen == format) {
                Some(index) => {
                    formats.remove(index);
                }
                None => formats.push(format),
            }
            self.pending.replace(Some(formats));
        }
        self.sync_format_buttons();
        self.view.grab_focus();
    }

    fn sync_format_buttons(&self) {
        let formats = self
            .pending
            .borrow()
            .clone()
            .unwrap_or_else(|| self.formats_at_cursor());
        self.syncing.set(true);
        for (format, button) in &self.format_buttons {
            button.set_active(formats.contains(format));
        }
        self.syncing.set(false);
    }

    /// The lines the selection touches, or the cursor's line.
    fn selected_lines(&self) -> std::ops::RangeInclusive<i32> {
        let buffer = self.view.buffer();
        match buffer.selection_bounds() {
            Some((start, end)) => start.line()..=end.line(),
            None => {
                let line = buffer.iter_at_mark(&buffer.get_insert()).line();
                line..=line
            }
        }
    }

    /// Bulleted or numbered list on the selected lines, or off when they all have it.
    fn toggle_list(&self, ordered: bool) {
        let lines = self.selected_lines();
        let has = |text: &str| match ordered {
            true => rich_text::numbered_marker(text).is_some(),
            false => text.starts_with(BULLET),
        };
        let all = lines.clone().all(|line| has(&self.line_text(line)));
        let buffer = self.view.buffer();
        self.quiet.set(true);
        for (index, line) in lines.enumerate() {
            let marker = rich_text::marker_len(&self.line_text(line));
            if let Some(mut start) = buffer.iter_at_line(line) {
                let mut end = start;
                end.forward_chars(marker as i32);
                buffer.delete(&mut start, &mut end);
            }
            if !all && let Some(mut start) = buffer.iter_at_line(line) {
                let marker = match ordered {
                    true => format!("{}. ", index + 1),
                    false => BULLET.to_owned(),
                };
                buffer.insert(&mut start, &marker);
            }
        }
        self.quiet.set(false);
        self.view.grab_focus();
    }

    /// Quote on the selected lines, or off when they all are quoted.
    fn toggle_quote(&self) {
        let lines = self.selected_lines();
        let buffer = self.view.buffer();
        let last = buffer.line_count() - 1;
        let pending = self.pending_quote.get();
        let quoted = |line: i32| {
            pending == Some(line)
                || buffer
                    .iter_at_line(line)
                    .is_some_and(|start| !start.is_end() && rich_text::is_quoted(&start))
        };
        if lines.clone().all(quoted) {
            if let Some(start) = buffer.iter_at_line(*lines.start()) {
                let end = buffer
                    .iter_at_line(lines.end() + 1)
                    .unwrap_or_else(|| buffer.end_iter());
                buffer.remove_tag_by_name(rich_text::QUOTE, &start, &end);
            }
            self.pending_quote.set(None);
        } else {
            for line in lines.clone() {
                rich_text::tag_line(&buffer, rich_text::QUOTE, line);
            }
            // An empty last line has nothing to hold the tag yet.
            if lines.contains(&last) && self.line_text(last).is_empty() {
                self.pending_quote.set(Some(last));
            }
        }
        self.view.grab_focus();
    }

    /// Asks for the address (and the text, with nothing selected), then links it.
    fn ask_link(self: &Rc<Self>) {
        let buffer = self.view.buffer();
        let selected = buffer
            .selection_bounds()
            .map(|(start, end)| (start.offset(), end.offset()));
        let fields = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(12)
            .build();
        let shown = gtk::Entry::builder()
            .placeholder_text(gettext("Text to display"))
            .build();
        let address = gtk::Entry::builder()
            .placeholder_text(gettext("Address"))
            .activates_default(true)
            .build();
        if selected.is_none() {
            fields.append(&shown);
        }
        fields.append(&address);
        let dialog = adw::AlertDialog::new(Some(gettext("Insert Link").as_str()), None);
        dialog.set_extra_child(Some(&fields));
        dialog.add_responses(&[
            ("cancel", &gettext("Cancel")),
            ("insert", &gettext("Insert")),
        ]);
        dialog.set_response_appearance("insert", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("insert"));
        dialog.set_close_response("cancel");
        let weak = Rc::downgrade(self);
        dialog.connect_response(None, move |_, response| {
            if response == "insert"
                && let Some(composer) = weak.upgrade()
            {
                composer.link(selected, &address.text(), &shown.text());
            }
        });
        dialog.present(Some(&self.view));
    }

    fn link(&self, selected: Option<(i32, i32)>, address: &str, shown: &str) {
        let address = address.trim();
        if address.is_empty() {
            return;
        }
        let url = if address.contains("://") {
            address.to_owned()
        } else {
            format!("https://{address}")
        };
        let buffer = self.view.buffer();
        let tag = rich_text::link_tag(&buffer, &self.links, &url);
        let (start, end) = match selected {
            Some((start, end)) => {
                // A new address replaces the old one on that text.
                let (from, to) = (buffer.iter_at_offset(start), buffer.iter_at_offset(end));
                for name in self.links.borrow().keys() {
                    if *name != tag.name().unwrap_or_default() {
                        buffer.remove_tag_by_name(name, &from, &to);
                    }
                }
                (start, end)
            }
            None => {
                let text = if shown.trim().is_empty() {
                    url.as_str()
                } else {
                    shown.trim()
                };
                let mut at = buffer.iter_at_mark(&buffer.get_insert());
                let start = at.offset();
                self.quiet.set(true);
                buffer.insert(&mut at, text);
                self.quiet.set(false);
                (start, start + text.chars().count() as i32)
            }
        };
        buffer.apply_tag(
            &tag,
            &buffer.iter_at_offset(start),
            &buffer.iter_at_offset(end),
        );
        self.view.grab_focus();
    }

    fn edit_hint(&self) -> String {
        if self.format_toggle.is_active() {
            gettext("Ctrl+Enter saves, Escape cancels")
        } else {
            gettext("Enter saves, Escape cancels")
        }
    }

    /// Where people for "@" come from; without one, "@" is just text (New chat).
    pub fn set_mention_source(
        &self,
        source: impl Fn(String, Box<dyn Fn(Vec<MentionChoice>)>) + 'static,
    ) {
        *self.mention_source.borrow_mut() = Some(Box::new(source));
    }

    /// An "@" before the cursor, at the start or after a space, with no line break after it:
    /// asks for the people it may name.
    fn find_mention(self: &Rc<Self>) {
        let buffer = self.view.buffer();
        let cursor = buffer.iter_at_mark(&buffer.get_insert());
        let Some(line_start) = buffer.iter_at_line(cursor.line()) else {
            return;
        };
        let before: Vec<char> = buffer.text(&line_start, &cursor, false).chars().collect();
        let at = before.iter().rposition(|character| *character == '@');
        let query = at.and_then(|at| {
            let starts_word = at == 0 || before[at - 1].is_whitespace();
            let query: String = before[at + 1..].iter().collect();
            let offset = line_start.offset() + at as i32;
            let mentioned = rich_text::is_mention(&buffer.iter_at_offset(offset));
            (starts_word && !mentioned && query.chars().count() <= 40 && !query.starts_with(' '))
                .then_some((offset, query))
        });
        let Some((offset, query)) = query else {
            self.hide_mentions();
            return;
        };
        if self.mention_source.borrow().is_none() {
            return;
        }
        self.mention_query.replace(Some((offset, query.clone())));
        let serial = self.mention_serial.get().wrapping_add(1);
        self.mention_serial.set(serial);
        let weak = Rc::downgrade(self);
        let reply = Box::new(move |found: Vec<MentionChoice>| {
            if let Some(composer) = weak.upgrade()
                && composer.mention_serial.get() == serial
            {
                composer.show_mentions(found);
            }
        });
        if let Some(source) = self.mention_source.borrow().as_ref() {
            source(query, reply);
        }
    }

    fn show_mentions(&self, mut found: Vec<MentionChoice>) {
        found.truncate(MENTION_LIMIT);
        if found.is_empty() || self.mention_query.borrow().is_none() {
            self.hide_mentions();
            return;
        }
        self.mention_list.remove_all();
        for choice in &found {
            let row = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .margin_top(6)
                .margin_bottom(6)
                .margin_start(12)
                .margin_end(12)
                .build();
            row.append(
                &gtk::Label::builder()
                    .label(&choice.input.text)
                    .xalign(0.0)
                    .build(),
            );
            if !choice.detail.is_empty() {
                row.append(
                    &gtk::Label::builder()
                        .label(&choice.detail)
                        .xalign(0.0)
                        .ellipsize(gtk::pango::EllipsizeMode::End)
                        .css_classes(["caption", "dimmed"])
                        .build(),
                );
            }
            self.mention_list.append(&row);
        }
        self.mention_list
            .select_row(self.mention_list.row_at_index(0).as_ref());
        self.mention_results.replace(found);
        let buffer = self.view.buffer();
        let cursor = buffer.iter_at_mark(&buffer.get_insert());
        let place = self.view.iter_location(&cursor);
        let (x, y) =
            self.view
                .buffer_to_window_coords(gtk::TextWindowType::Widget, place.x(), place.y());
        let point = self
            .view
            .compute_point(&self.widget, &gtk::graphene::Point::new(x as f32, y as f32));
        if let Some(point) = point {
            let rect = gdk::Rectangle::new(point.x() as i32, point.y() as i32, 1, place.height());
            self.mention_popover.set_pointing_to(Some(&rect));
        }
        self.mention_popover.popup();
    }

    /// The cursor went somewhere else than the "@query" being typed: the list closes.
    fn leave_mention(&self) {
        let Some((offset, query)) = self.mention_query.borrow().clone() else {
            return;
        };
        let buffer = self.view.buffer();
        let cursor = buffer.iter_at_mark(&buffer.get_insert()).offset();
        // One past the end too: the character just typed is in the buffer before the list
        // hears of it.
        let end = offset + 1 + query.chars().count() as i32 + 1;
        if buffer.has_selection() || cursor <= offset || cursor > end {
            self.hide_mentions();
        }
    }

    fn hide_mentions(&self) {
        // A search still running for the old "@" must not open the list again.
        self.mention_serial
            .set(self.mention_serial.get().wrapping_add(1));
        self.mention_query.replace(None);
        self.mention_results.borrow_mut().clear();
        if self.mention_popover.is_visible() {
            self.mention_popover.popdown();
        }
    }

    /// Puts "@Name" in place of what was typed after the "@", as a mention.
    fn pick_mention(&self, index: i32) {
        let input = self
            .mention_results
            .borrow()
            .get(index as usize)
            .map(|choice| choice.input.clone());
        let query = self.mention_query.borrow().clone();
        let (Some(input), Some((offset, typed))) = (input, query) else {
            return;
        };
        self.hide_mentions();
        let buffer = self.view.buffer();
        let mut start = buffer.iter_at_offset(offset);
        let mut end = buffer.iter_at_offset(offset + 1 + typed.chars().count() as i32);
        let spelled = format!("@{}", input.text);
        self.quiet.set(true);
        buffer.delete(&mut start, &mut end);
        buffer.insert(&mut start, &format!("{spelled} "));
        let from = buffer.iter_at_offset(offset);
        let to = buffer.iter_at_offset(offset + spelled.chars().count() as i32);
        let (from, to) = (from.offset(), to.offset());
        let tag = rich_text::mention_tag(&buffer, &self.mentions, &input);
        buffer.apply_tag(
            &tag,
            &buffer.iter_at_offset(from),
            &buffer.iter_at_offset(to),
        );
        // In a quoted line the mention is quoted too.
        let line = buffer.iter_at_offset(from).line();
        if buffer
            .iter_at_line(line)
            .is_some_and(|start| rich_text::is_quoted(&start))
        {
            rich_text::tag_line(&buffer, rich_text::QUOTE, line);
        }
        self.quiet.set(false);
    }

    /// The files attached and not sent yet.
    pub fn attached(&self) -> Vec<Attachment> {
        self.files.borrow().clone()
    }

    pub fn add_files(&self, files: impl IntoIterator<Item = impl Into<Attachment>>) {
        if matches!(*self.mode.borrow(), Mode::Edit { .. }) {
            return;
        }
        self.attach(files);
        self.update_send();
        self.focus();
    }

    /// Attaches again what was attached to this conversation's next message.
    pub fn restore_files(&self, files: Vec<Attachment>) {
        self.attach(files);
        self.update_send();
    }

    /// Whether the clipboard holds what this box takes besides text.
    fn can_paste_more(&self) -> bool {
        self.attachable.get()
            && !self.is_editing()
            && paste::holds_more_than_text(&self.view.clipboard())
    }

    /// The text view's menu opens: it offers Paste for text only, so it is switched on after.
    fn offer_paste(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            if let Some(composer) = weak.upgrade()
                && composer.can_paste_more()
            {
                composer.view.action_set_enabled("clipboard.paste", true);
            }
        });
    }

    /// Pastes pictures and files. False when the text view pastes its text itself.
    fn paste(self: &Rc<Self>) -> bool {
        if self.paste_text.get() || !self.can_paste_more() {
            return false;
        }
        let clipboard = self.view.clipboard();
        self.pasting.set(self.pasting.get() + 1);
        self.update_send();
        let serial = self.paste_serial.get();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let pasted = paste::read(&clipboard).await;
            let Some(composer) = weak.upgrade() else {
                return;
            };
            if composer.paste_serial.get() == serial {
                composer.pasting.set(composer.pasting.get() - 1);
                match pasted {
                    // During an edit begun meanwhile they wait for the next message.
                    Pasted::Attachments(attachments) => composer.attach(attachments),
                    // It was not meant for the message being edited.
                    Pasted::Text if composer.is_editing() => {}
                    Pasted::Text => {
                        composer.paste_text.set(true);
                        composer.view.emit_paste_clipboard();
                        composer.paste_text.set(false);
                    }
                    Pasted::Unreadable => {
                        if let Some(notice) = composer.on_notice.borrow().as_ref() {
                            notice(&gettext("Could not paste the picture"));
                        }
                    }
                }
            }
            composer.update_send();
        });
        true
    }

    fn attach(&self, attachments: impl IntoIterator<Item = impl Into<Attachment>>) {
        {
            let mut files = self.files.borrow_mut();
            for attachment in attachments {
                let attachment = attachment.into();
                let usable = match &attachment {
                    Attachment::File(path) => path.is_file(),
                    Attachment::Picture(_) | Attachment::Gif(_) | Attachment::Sticker(_) => true,
                };
                if usable && !files.contains(&attachment) {
                    files.push(attachment);
                }
            }
        }
        self.draw_files();
    }

    fn draw_files(&self) {
        while let Some(child) = self.files_box.first_child() {
            self.files_box.remove(&child);
        }
        let files = self.files.borrow().clone();
        for (index, attachment) in files.iter().enumerate() {
            let name = attachment.name();
            let size = attachment
                .size()
                .map(|size| glib::format_size(size).to_string())
                .unwrap_or_default();
            let chip = gtk::Box::builder()
                .spacing(6)
                .css_classes(["card", "attachment-chip"])
                .build();
            match attachment {
                Attachment::File(path) => {
                    chip.append(&gtk::Image::from_gicon(&file_icon(path)));
                }
                Attachment::Picture(picture) => {
                    chip.add_css_class("with-picture");
                    chip.append(&thumbnail(&picture.texture));
                }
                Attachment::Gif(gif) => {
                    chip.add_css_class("with-picture");
                    let size = (gif.preview_width, gif.preview_height);
                    chip.append(&self.preview(crate::gifs::preview(gif), size));
                }
                Attachment::Sticker(sticker) => {
                    chip.add_css_class("with-picture");
                    chip.append(&self.preview(crate::gifs::sticker_preview(sticker), (1, 1)));
                }
            }
            let text = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .valign(gtk::Align::Center)
                .build();
            text.append(
                &gtk::Label::builder()
                    .label(&name)
                    .xalign(0.0)
                    .max_width_chars(24)
                    .ellipsize(gtk::pango::EllipsizeMode::Middle)
                    .css_classes(["caption-heading"])
                    .build(),
            );
            // A GIF has none: only its address goes out.
            text.append(
                &gtk::Label::builder()
                    .label(&size)
                    .visible(!size.is_empty())
                    .xalign(0.0)
                    .css_classes(["caption", "dimmed"])
                    .build(),
            );
            chip.append(&text);
            let remove = gtk::Button::builder()
                .icon_name("window-close-symbolic")
                .tooltip_text(tr!("Remove {name}", name = name))
                .valign(gtk::Align::Center)
                .css_classes(["flat", "circular"])
                .build();
            // The chip's position is the file's; the composer redraws after a removal.
            remove.set_action_name(Some("composer.remove-file"));
            remove.set_action_target_value(Some(&(index as u32).to_variant()));
            chip.append(&remove);
            self.files_box.append(&chip);
        }
        let editing = matches!(*self.mode.borrow(), Mode::Edit { .. });
        self.files_box.set_visible(!editing && !files.is_empty());
    }

    fn remove_file(&self, index: usize) {
        {
            let mut files = self.files.borrow_mut();
            if index < files.len() {
                files.remove(index);
            }
        }
        self.draw_files();
        self.update_send();
    }

    /// The remove buttons of the file chips go through this action.
    pub fn install_actions(self: &Rc<Self>) {
        let group = gio::SimpleActionGroup::new();
        let remove = gio::SimpleAction::new("remove-file", Some(glib::VariantTy::UINT32));
        let weak = Rc::downgrade(self);
        remove.connect_activate(move |_, parameter| {
            if let (Some(composer), Some(index)) = (
                weak.upgrade(),
                parameter.and_then(|value| value.get::<u32>()),
            ) {
                composer.remove_file(index as usize);
            }
        });
        group.add_action(&remove);
        self.widget.insert_action_group("composer", Some(&group));
    }

    fn choose_files(self: &Rc<Self>, button: &gtk::Button) {
        let dialog = gtk::FileDialog::builder()
            .title(gettext("Attach"))
            .modal(true)
            .build();
        let window = button.root().and_downcast::<gtk::Window>();
        let weak = Rc::downgrade(self);
        dialog.open_multiple(window.as_ref(), gio::Cancellable::NONE, move |result| {
            let (Some(composer), Ok(list)) = (weak.upgrade(), result) else {
                return;
            };
            let paths = (0..list.n_items())
                .filter_map(|index| list.item(index).and_downcast::<gio::File>())
                .filter_map(|file| file.path());
            composer.add_files(paths.collect::<Vec<_>>());
        });
    }

    pub fn focus(&self) {
        self.view.grab_focus();
    }

    /// The message is being scheduled: it must not go out twice.
    pub fn set_busy(&self, busy: bool) {
        self.busy.set(busy);
        self.update_send();
    }

    pub fn allow_schedule(&self, allowed: bool) {
        self.schedulable.set(allowed);
        self.update_send();
    }

    pub fn connect_schedule(&self, handler: impl Fn() + 'static) {
        self.schedule_button.connect_clicked(move |_| handler());
    }

    /// Voice messages go to chats only, as in Teams.
    pub fn allow_voice(&self, allowed: bool) {
        self.voice_button.set_visible(allowed);
    }

    pub fn connect_record(&self, handler: impl Fn() + 'static) {
        self.voice_button.connect_clicked(move |_| handler());
    }

    /// The recording bar in place of the message box.
    pub fn set_recording(&self, recording: bool) {
        self.input.set_visible(!recording);
        if !recording {
            self.view.grab_focus();
        }
    }

    /// Hides Attach where files cannot go yet (a chat that does not exist).
    pub fn allow_files(&self, allowed: bool) {
        self.attachable.set(allowed);
        self.attach_button.set_visible(allowed);
        self.gif_button
            .set_visible(allowed && self.fun.borrow().is_some());
    }

    pub fn offer_gifs(self: &Rc<Self>, context: &Ctx) {
        let weak = Rc::downgrade(self);
        let picker = FunPicker::new(context, move |attachment| {
            if let Some(composer) = weak.upgrade() {
                composer.add_files([attachment]);
            }
        });
        self.gif_button.set_popover(Some(&picker.popover));
        self.gif_button.set_visible(self.attachable.get());
        self.fun.replace(Some((picker, context.clone())));
    }

    fn preview(&self, image: teams_core::ImageRef, size: (u32, u32)) -> gtk::Overlay {
        let picture = gtk::Picture::new();
        if let Some((_, context)) = self.fun.borrow().as_ref() {
            fun_picker::load(context, image, &picture, THUMBNAIL.1);
        }
        thumbnail_of(&picture, size)
    }
}

/// How high a pasted picture is shown above the box, and how wide at most.
const THUMBNAIL: (i32, i32) = (56, 120);

fn thumbnail(texture: &gdk::Texture) -> gtk::Overlay {
    let size = (texture.width() as u32, texture.height() as u32);
    thumbnail_of(&gtk::Picture::for_paintable(texture), size)
}

fn thumbnail_of(picture: &gtk::Picture, size: (u32, u32)) -> gtk::Overlay {
    let (height, widest) = THUMBNAIL;
    let ratio = f64::from(size.0) / f64::from(size.1.max(1));
    let width = (f64::from(height) * ratio).round() as i32;
    picture.set_content_fit(gtk::ContentFit::Cover);
    picture.set_accessible_role(gtk::AccessibleRole::Presentation);
    // Over a box of the wanted size: a picture alone asks for its full size.
    let place = gtk::Box::builder()
        .width_request(width.clamp(height / 2, widest))
        .height_request(height)
        .build();
    let thumbnail = gtk::Overlay::builder()
        .child(&place)
        .halign(gtk::Align::Start)
        .valign(gtk::Align::Center)
        .overflow(gtk::Overflow::Hidden)
        .css_classes(["attachment-thumbnail"])
        .build();
    thumbnail.add_overlay(picture);
    thumbnail
}

fn file_icon(path: &std::path::Path) -> gio::Icon {
    let (content_type, _) = gio::content_type_guess(Some(path), None);
    gio::content_type_get_symbolic_icon(&content_type)
}

impl Drop for Composer {
    /// The "@" list hangs off the box: GTK wants it detached before the box goes.
    fn drop(&mut self) {
        self.mention_popover.unparent();
    }
}

#[cfg(test)]
mod mention_choice_tests {
    use teams_core::{MentionCandidate, PersonCandidate, PersonSource};

    use super::MentionChoice;

    #[test]
    fn each_entry_says_what_it_is() {
        let person = |job_title: Option<&str>| {
            MentionCandidate::Person(PersonCandidate {
                user_id: "u1".to_owned(),
                display_name: "Mei Lin".to_owned(),
                mail: Some("mei@demo.example".to_owned()),
                job_title: job_title.map(str::to_owned),
                source: PersonSource::Member,
            })
        };
        let detail = |candidate: MentionCandidate| MentionChoice::of(&candidate).detail;
        assert_eq!(detail(person(Some("Designer"))), "Designer");
        assert_eq!(detail(person(Some(" "))), "mei@demo.example");
        let outsider = |mail: Option<&str>| {
            MentionCandidate::Person(PersonCandidate {
                user_id: "u2".to_owned(),
                display_name: "Ana Costa".to_owned(),
                mail: mail.map(str::to_owned),
                job_title: None,
                source: PersonSource::NotInChat,
            })
        };
        assert_eq!(
            detail(outsider(Some("ana@demo.example"))),
            "Not in this chat · ana@demo.example"
        );
        assert_eq!(detail(outsider(None)), "Not in this chat");
        let tag = |member_count| MentionCandidate::Tag {
            tag_id: "t".to_owned(),
            name: "Designers".to_owned(),
            member_count,
        };
        assert_eq!(detail(tag(Some(3))), "Tag · 3 people");
        assert_eq!(detail(tag(Some(1))), "Tag · 1 person");
        assert_eq!(detail(tag(None)), "Tag");
        let channel = MentionCandidate::Channel {
            channel_id: "c".to_owned(),
            name: "General".to_owned(),
        };
        assert_eq!(detail(channel.clone()), "Channel");
        assert_eq!(MentionChoice::of(&channel).input.text, "General");
    }

    #[test]
    fn up_to_five_messages_are_quoted_each_once() {
        let quote = |id: usize| super::Quote {
            id: id.to_string(),
            author: "Ana".to_owned(),
            preview: String::new(),
        };
        let mut quotes = Vec::new();
        for id in 0..super::MAX_QUOTES {
            assert!(super::add_quote(&mut quotes, quote(id)));
        }
        assert!(super::add_quote(&mut quotes, quote(0)));
        assert!(!super::add_quote(&mut quotes, quote(super::MAX_QUOTES)));
        let ids: Vec<_> = quotes.iter().map(|quote| quote.id.as_str()).collect();
        assert_eq!(ids, ["0", "1", "2", "3", "4"]);
    }
}
