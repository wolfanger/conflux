//! The open chat or channel: message list and composer.

use chrono::{DateTime, Utc};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use store::MessageRecord;

use adw::prelude::*;
use std::time::Instant;

use gtk::{gdk, gio, glib};

use super::composer::{Composer, MAX_QUOTES, MentionChoice, Outgoing, Quote};
use super::forward;
use super::pin_bar::{PinBar, Pinned};
use super::rows::{self, FocusAfter, MessageItem, Row};
use super::{Ctx, Target, splice_diff};

use calling::voice_recording::VoiceRecording;

use crate::attachment::Attachment;
use crate::backend::{Body, Change, Command, Drafts, ReplyTo, history, marks};
use crate::format::Clock;
use crate::i18n::{gettext, tr};
use crate::settings::ChannelPostOrder;
use crate::typing;

const PAGE: usize = 60;
/// Messages read from the cache at most to show one found by search.
const REVEAL_LIMIT: usize = 3000;
const STICK_SLACK: f64 = 48.0;
/// A position anchor that no relayout used within this time is dropped.
const ANCHOR_WINDOW: std::time::Duration = std::time::Duration::from_millis(400);

pub struct Conversation {
    pub widget: gtk::Box,
    context: Ctx,
    model: gio::ListStore,
    rows: RefCell<Vec<Row>>,
    scroller: gtk::ScrolledWindow,
    list: gtk::ListBox,
    /// Keep the newest message in view while the list grows: at the bottom, or at the top of a
    /// channel whose newest posts come first.
    stick: Cell<bool>,
    /// How a channel orders its posts (Preferences › Chats and Channels).
    post_order: Cell<ChannelPostOrder>,
    /// The box, the upload and the typing line, above the posts or below the messages.
    typing_clamp: adw::Clamp,
    /// Distance from the bottom to restore after older messages were added above (rows that keep
    /// their place where the newest come first: `keep_in_view`).
    anchor: Rc<Cell<Option<f64>>>,
    target: RefCell<Option<Target>>,
    limit: Cell<usize>,
    /// The gap ([`history::gap`]) an older page was asked for on its own.
    gap_asked: Rc<Cell<Option<chrono::DateTime<chrono::Utc>>>>,
    pub composer: Rc<Composer>,
    /// Why you cannot write here, in place of the message box.
    locked: gtk::Label,
    drafts: RefCell<HashMap<String, Body>>,
    /// "Mei Lin is typing..." above the composer.
    typing_label: gtk::Label,
    /// When your typing signal last went out, for the 20-second interval.
    typing_sent: Cell<Option<Instant>>,
    /// Files of a message that failed in a conversation not open then.
    unsent_files: RefCell<HashMap<String, Vec<Attachment>>>,
    /// "Uploading “report.pdf”…" and its bar, above the composer while a message's files upload.
    upload: adw::Clamp,
    upload_label: gtk::Label,
    upload_bar: gtk::ProgressBar,
    /// The last file reached 100: the message is on its way, and goes when it shows.
    uploaded: Cell<bool>,
    /// The messages checked for a forward (Forward › Multiple messages), in a chat.
    selection: RefCell<Option<forward::Selection>>,
    /// The pictures in the checked messages, for the limit of 5.
    selected_images: Cell<usize>,
    /// Chats whose message is being scheduled right now.
    scheduling: RefCell<std::collections::HashSet<String>>,
    /// Each listed message's check while checking, to show what can be checked next.
    checks: RefCell<HashMap<String, glib::WeakRef<gtk::CheckButton>>>,
    /// "2 selected", Cancel and Next in place of the box while checking.
    select_bar: adw::Clamp,
    select_count: gtk::Label,
    select_next: gtk::Button,
    focus: FocusTrail,
    /// What is pinned in the open conversation.
    pin_bar: Rc<PinBar>,
    /// The messages being saved or pinned right now, by the action.
    marking: RefCell<HashSet<(&'static str, String)>>,
    /// Shows one thread beside its conversation.
    pane: bool,
    /// Opens a thread beside this conversation, at one of its messages. Without it, threads show
    /// among the messages.
    open_thread: RefCell<Option<OpenThread>>,
    /// The open conversation has threads: replies are not among its messages.
    threads: Cell<bool>,
    /// Up to when the open chat was read as it opened.
    read_until: Cell<Option<DateTime<Utc>>>,
    /// The newest reply seen of the threads opened here, by conversation and root.
    threads_seen: RefCell<HashMap<(String, String), DateTime<Utc>>>,
    /// The next reply goes to the chat as well as into the thread.
    share_in_main: Cell<bool>,
    /// Shows that choice, and hears that a reply took it with it.
    show_share: RefCell<Option<ShowShare>>,
    /// What unsent texts of other conversations answer, to answer it again when they open.
    unsent_replies: RefCell<HashMap<String, ReplyTo>>,
    /// What was typed for conversations that went away.
    gone_drafts: RefCell<HashMap<String, Body>>,
}

type ShowShare = Rc<dyn Fn(bool)>;
type OpenThread = Rc<dyn Fn(&Target, &str, Option<&str>)>;

/// Where the keyboard focus was in the window, to give it back when the row it is in is made
/// again.
#[derive(Default)]
struct FocusTrail {
    /// The last widget that had it. While a menu closes, nothing has it for a moment.
    last: glib::WeakRef<gtk::Widget>,
    /// The last one outside the menus of the messages: the message box when the pointer opened
    /// the menu, the message when the keyboard did.
    outside_menus: glib::WeakRef<gtk::Widget>,
}

/// The message with the keyboard focus, before rows change.
struct FocusedRow {
    widget: gtk::ListBoxRow,
    shown: Row,
    below: Option<Row>,
    index: usize,
}

/// How often the scheduled messages are read again, in seconds (as Rusty Teams).
const SCHEDULED_TICK: u32 = 60;

fn lock_text(lock: store::ChannelLock, reply: bool) -> String {
    use store::ChannelLock as Lock;
    match (lock, reply) {
        (Lock::TeamArchived, _) => {
            gettext("This team was archived, so you can't post any more messages.")
        }
        (Lock::ChannelArchived, _) => {
            gettext("This channel was archived, so you can't post any more messages.")
        }
        (Lock::Muted, true) => gettext("You've been muted, so you can't reply."),
        (Lock::Muted, false) => gettext("You've been muted, so you can't start a conversation."),
        (Lock::Moderated, true) => gettext("Only channel moderators can reply."),
        (Lock::Moderated, false) => gettext("Only channel moderators can post in this channel."),
    }
}

fn time_passed() -> String {
    gettext("This time has already passed.")
}

impl Conversation {
    pub fn new(context: Ctx) -> Rc<Conversation> {
        Self::build(context, false)
    }

    /// One thread beside its conversation, as messages and not as a post's card.
    pub fn thread_pane(context: Ctx) -> Rc<Conversation> {
        Self::build(context, true)
    }

    pub fn connect_open_thread(&self, open: impl Fn(&Target, &str, Option<&str>) + 'static) {
        self.open_thread.replace(Some(Rc::new(open)));
    }

    /// Whether replies of this conversation open beside it: a channel laid out as threads, or a
    /// chat Teams gave threads.
    fn has_threads(&self, target: &Target) -> bool {
        if self.open_thread.borrow().is_none() || target.thread_root.is_some() {
            return false;
        }
        let store = &self.context.backend.store;
        if target.channel {
            return store.channel_threaded(&target.id).unwrap_or(false);
        }
        let chat = store.chat(&target.id).ok().flatten();
        chat.is_some_and(|chat| chat.threaded == Some(true))
    }

    /// Opens the thread of this message, at the message if it is a reply.
    fn show_thread(&self, message_id: &str) -> bool {
        let Some((target, record)) = self.record(message_id) else {
            return false;
        };
        let open = self.open_thread.borrow().clone();
        let Some(open) = open.filter(|_| self.threads.get()) else {
            return false;
        };
        let reply = rows::thread_of(&record);
        let root = reply.unwrap_or(message_id);
        open(&target, root, reply.map(|_| message_id));
        true
    }

    /// The thread was looked at: "New" goes, until the next reply.
    pub fn thread_seen(&self, conversation_id: &str, root: &str) {
        let store = &self.context.backend.store;
        let replies = store.thread_messages(conversation_id, root);
        let newest = replies
            .unwrap_or_default()
            .iter()
            .map(|reply| reply.created_at)
            .max();
        if let Some(newest) = newest {
            let key = (conversation_id.to_owned(), root.to_owned());
            let before = self.threads_seen.borrow_mut().insert(key, newest);
            if before != Some(newest) {
                self.reload();
            }
        }
    }

    fn thread_is_new(&self, target: &Target, root: &str, newest: &MessageRecord) -> bool {
        if newest.sender_id.is_some() && newest.sender_id == self.context.me() {
            return false;
        }
        let key = (target.id.clone(), root.to_owned());
        let seen = self.threads_seen.borrow().get(&key).copied();
        if seen.is_some_and(|seen| newest.created_at <= seen) {
            return false;
        }
        if !target.channel {
            let read = self.read_until.get();
            return read.is_some_and(|read| newest.created_at > read);
        }
        // Teams keeps the newest reply read of each thread, by its id.
        let state = self.context.backend.store.thread_state(&target.id, root);
        let unread_after = state.ok().flatten().and_then(|state| state.unread_after);
        let id = newest.message_id.parse::<i64>().ok();
        unread_after.zip(id).is_some_and(|(after, id)| id > after)
    }

    pub fn connect_share(&self, show: impl Fn(bool) + 'static) {
        self.show_share.replace(Some(Rc::new(show)));
    }

    /// "Send to: Thread and Chat" is for one reply.
    fn share_next(&self, share: bool) {
        self.share_in_main.set(share);
        let show = self.show_share.borrow().clone();
        if let Some(show) = show {
            show(share);
        }
    }

    pub fn set_share_in_main(&self, share: bool) {
        self.share_in_main.set(share);
    }

    fn build(context: Ctx, pane: bool) -> Rc<Conversation> {
        let model = gio::ListStore::new::<glib::BoxedAnyObject>();
        // The arrow keys go from message to message, Tab through the controls of one and then on
        // to the box: not through every message on the way.
        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .tab_behavior(gtk::ListTabBehavior::Item)
            .css_classes(["messages"])
            .build();
        let entry = FocusEntry::new(&list);
        let clamp = adw::Clamp::builder()
            .maximum_size(960)
            .tightening_threshold(600)
            .child(&entry)
            .build();
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&clamp)
            .build();
        let composer = Composer::new();
        composer.install_actions();
        composer.offer_gifs(&context);
        let typing_label = gtk::Label::builder()
            .xalign(0.0)
            .margin_start(12)
            .margin_end(12)
            .margin_top(2)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .css_classes(["caption", "dimmed", "typing"])
            .label(" ")
            .build();
        let upload_label = gtk::Label::builder()
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::Middle)
            .css_classes(["caption"])
            .build();
        let upload_bar = gtk::ProgressBar::new();
        upload_bar.update_relation(&[gtk::accessible::Relation::LabelledBy(&[
            upload_label.upcast_ref()
        ])]);
        let upload_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .margin_start(12)
            .margin_end(12)
            .margin_top(6)
            .build();
        upload_box.append(&upload_label);
        upload_box.append(&upload_bar);
        let upload = adw::Clamp::builder()
            .maximum_size(960)
            .tightening_threshold(600)
            .child(&upload_box)
            .visible(false)
            .build();
        let widget = gtk::Box::new(gtk::Orientation::Vertical, 0);
        // The typing line, the upload and the composer line up with the messages' clamp.
        let typing_clamp = adw::Clamp::builder()
            .maximum_size(960)
            .tightening_threshold(600)
            .child(&typing_label)
            .build();
        let pin_bar = PinBar::new();
        widget.append(&pin_bar.widget);
        widget.append(&scroller);
        widget.append(&typing_clamp);
        widget.append(&upload);
        widget.append(&composer.widget);
        let locked = gtk::Label::builder()
            .wrap(true)
            .margin_start(12)
            .margin_end(12)
            .margin_top(12)
            .margin_bottom(18)
            .visible(false)
            .css_classes(["dimmed"])
            .build();
        widget.append(&locked);
        // Rusty Teams' forward footer: the count, Cancel and Next.
        let select_count = gtk::Label::builder()
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build();
        let select_cancel = gtk::Button::builder().label(gettext("Cancel")).build();
        let select_next = gtk::Button::builder()
            .label(forward::next())
            .css_classes(["suggested-action"])
            .build();
        let select_box = gtk::Box::builder()
            .spacing(6)
            .margin_start(12)
            .margin_end(12)
            .margin_top(6)
            .margin_bottom(12)
            .css_classes(["card", "forward-select"])
            .build();
        select_box.append(
            &gtk::Image::builder()
                .icon_name("mail-forward-symbolic")
                .css_classes(["dimmed"])
                .build(),
        );
        select_box.append(&select_count);
        select_box.append(&select_cancel);
        select_box.append(&select_next);
        let select_bar = adw::Clamp::builder()
            .maximum_size(960)
            .tightening_threshold(600)
            .child(&select_box)
            .visible(false)
            .build();
        widget.append(&select_bar);

        let conversation = Rc::new(Conversation {
            widget,
            context,
            model,
            rows: RefCell::default(),
            scroller,
            list: list.clone(),
            stick: Cell::new(true),
            post_order: Cell::new(ChannelPostOrder::default()),
            typing_clamp,
            anchor: Rc::new(Cell::new(None)),
            target: RefCell::default(),
            limit: Cell::new(PAGE),
            gap_asked: Rc::default(),
            composer,
            drafts: RefCell::default(),
            typing_label,
            typing_sent: Cell::new(None),
            unsent_files: RefCell::default(),
            upload,
            upload_label,
            upload_bar,
            uploaded: Cell::new(false),
            selection: RefCell::default(),
            selected_images: Cell::new(0),
            scheduling: RefCell::default(),
            checks: RefCell::default(),
            select_bar,
            select_count,
            select_next,
            focus: FocusTrail::default(),
            pin_bar,
            marking: RefCell::default(),
            locked,
            pane,
            open_thread: RefCell::default(),
            threads: Cell::default(),
            read_until: Cell::default(),
            threads_seen: RefCell::default(),
            share_in_main: Cell::default(),
            show_share: RefCell::default(),
            unsent_replies: RefCell::default(),
            gone_drafts: RefCell::default(),
        });
        conversation.install_actions();
        let weak = Rc::downgrade(&conversation);
        select_cancel.connect_clicked(move |_| {
            if let Some(conversation) = weak.upgrade() {
                conversation.cancel_selection();
            }
        });
        let weak = Rc::downgrade(&conversation);
        conversation.select_next.connect_clicked(move |_| {
            if let Some(conversation) = weak.upgrade() {
                conversation.forward_selected();
            }
        });
        // Escape leaves the checking, as in Teams.
        let keys = gtk::EventControllerKey::new();
        let weak = Rc::downgrade(&conversation);
        keys.connect_key_pressed(move |_, key, _, _| {
            if key == gdk::Key::Escape
                && let Some(conversation) = weak.upgrade()
                && conversation.selection.borrow().is_some()
            {
                conversation.cancel_selection();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        conversation.widget.add_controller(keys);
        // A personal account sends no files or pictures yet (Rusty Teams' personal send refuses
        // them).
        if conversation.context.backend.capabilities().files {
            conversation.accept_dropped_files();
        } else {
            conversation.composer.allow_files(false);
        }

        let weak = Rc::downgrade(&conversation);
        list.bind_model(Some(&conversation.model), move |object| {
            let Some(conversation) = weak.upgrade() else {
                return gtk::Label::new(None).upcast();
            };
            conversation.row_widget(object)
        });

        let adjustment = conversation.scroller.vadjustment();
        // The view does not follow the keyboard focus: GTK moves the focus on its own (a menu
        // closing, a row rebuilt) and the view jumped through the history with it. The list
        // keeps the row chosen with the arrow keys in sight with the adjustment instead; it
        // cannot find it itself inside the clamp.
        if let Some(viewport) = conversation
            .scroller
            .child()
            .and_downcast::<gtk::Viewport>()
        {
            viewport.set_scroll_to_focus(false);
        }
        list.set_adjustment(Some(&adjustment));
        conversation.follow_focus();
        let weak = Rc::downgrade(&conversation);
        entry.set_enter(move |direction| {
            weak.upgrade()
                .is_some_and(|conversation| conversation.focus_in_view(direction))
        });
        let weak = Rc::downgrade(&conversation);
        adjustment.connect_value_changed(move |adjustment| {
            if let Some(conversation) = weak.upgrade() {
                conversation.stick.set(conversation.at_rest(adjustment));
            }
        });
        let weak = Rc::downgrade(&conversation);
        adjustment.connect_upper_notify(move |adjustment| {
            if let Some(conversation) = weak.upgrade() {
                conversation.settle(adjustment);
            }
        });
        // The view got smaller or larger: the bar with the pinned messages came or went, the
        // message box grew, the window changed.
        let weak = Rc::downgrade(&conversation);
        adjustment.connect_page_size_notify(move |adjustment| {
            if let Some(conversation) = weak.upgrade()
                && conversation.stick.get()
                && conversation.anchor.get().is_none()
            {
                conversation.settle(adjustment);
            }
        });
        let weak = Rc::downgrade(&conversation);
        conversation.scroller.connect_edge_reached(move |_, edge| {
            let Some(conversation) = weak.upgrade() else {
                return;
            };
            if edge != conversation.older_edge() {
                return;
            }
            // Not at once: with the arrow keys the list gets here before it focuses the row it
            // chose, and loading may make that row again.
            let (weak, target) = (weak.clone(), conversation.target());
            glib::idle_add_local_once(move || {
                if let Some(conversation) = weak.upgrade()
                    && conversation.target() == target
                {
                    conversation.load_older();
                }
            });
        });

        let weak = Rc::downgrade(&conversation);
        let mentions = Rc::downgrade(&conversation);
        conversation
            .composer
            .set_mention_source(move |query, reply| {
                if let Some(conversation) = mentions.upgrade() {
                    conversation.mention_people(query, reply);
                }
            });
        let focused = Rc::downgrade(&conversation);
        conversation.composer.connect_focused(move || {
            if let Some(conversation) = focused.upgrade()
                && let Some(target) = conversation.target()
                && target.channel
            {
                conversation.context.backend.prefetch_mentions(&target.id);
            }
        });
        conversation.composer.connect_send(move |outgoing| {
            let Some(conversation) = weak.upgrade() else {
                return false;
            };
            conversation.send(outgoing)
        });
        conversation.connect_voice();
        conversation.connect_schedule();
        let weak = Rc::downgrade(&conversation);
        conversation.composer.connect_typing(move || {
            if let Some(conversation) = weak.upgrade() {
                conversation.typed();
            }
        });
        let weak = Rc::downgrade(&conversation);
        conversation.composer.connect_notice(move |text| {
            if let Some(conversation) = weak.upgrade() {
                conversation.toast(text);
            }
        });
        let weak = Rc::downgrade(&conversation);
        conversation.composer.connect_edit_ended(move || {
            if let Some(conversation) = weak.upgrade() {
                conversation.edit_ended();
            }
        });
        conversation
    }

    /// A row with a check before it while messages are checked for a forward; `item` is `None`
    /// for a call's line, which cannot be checked.
    fn checkable(self: &Rc<Self>, child: gtk::Widget, item: Option<&MessageItem>) -> gtk::Widget {
        let selection = self.selection.borrow();
        let Some(selection) = selection.as_ref() else {
            return child;
        };
        let check = gtk::CheckButton::builder()
            .valign(gtk::Align::Center)
            .margin_start(6)
            .active(item.is_some_and(|item| selection.contains(&item.id)))
            .build();
        let label = item.map_or_else(forward::select_message, |item| {
            forward::select_label(&item.sender_name, &item.time)
        });
        check.update_property(&[gtk::accessible::Property::Label(&label)]);
        show_reason(
            &check,
            forward::block_reason(item, selection, self.selected_images.get()).as_deref(),
        );
        if let Some(item) = item {
            let (weak, id) = (Rc::downgrade(self), item.id.clone());
            check.connect_toggled(move |check| {
                if let Some(conversation) = weak.upgrade() {
                    conversation.toggle_selected(&id, check);
                }
            });
            self.checks
                .borrow_mut()
                .insert(item.id.clone(), check.downgrade());
        }
        child.set_hexpand(true);
        let line = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        line.append(&check);
        line.append(&child);
        line.upcast()
    }

    fn row_widget(self: &Rc<Self>, object: &glib::Object) -> gtk::Widget {
        let Some(boxed) = object.downcast_ref::<glib::BoxedAnyObject>() else {
            return gtk::Label::new(None).upcast();
        };
        let row = boxed.borrow::<Row>();
        let selecting = self.selection.borrow().is_some();
        let list_row = gtk::ListBoxRow::builder()
            .activatable(false)
            .selectable(false)
            .build();
        list_row.update_property(&[gtk::accessible::Property::Label(&rows::spoken(&row))]);
        // A click beside the text leaves the focus in the message box and the view where it is:
        // the list would focus the row and scroll all of it into sight. Taken on release, after
        // the row's own buttons and before the list; on press it would take their clicks away.
        let click = gtk::GestureClick::builder()
            .button(gdk::BUTTON_PRIMARY)
            .build();
        click.connect_released(|gesture, _, _, _| {
            gesture.set_state(gtk::EventSequenceState::Claimed);
        });
        list_row.add_controller(click);
        let child = match &*row {
            Row::Day(label) => rows::day_widget(label),
            Row::Event(text) => rows::event_widget(text),
            Row::Recording {
                text,
                message_id,
                url,
            } => rows::recording_widget(text, message_id, url.as_deref()),
            Row::Message(item) => rows::message_widget(&self.context, item, &list_row, selecting),
            Row::Post { root, replies } => {
                let weak = Rc::downgrade(self);
                rows::post_widget(
                    &self.context,
                    root,
                    replies,
                    &list_row,
                    move |id, author| {
                        if let Some(conversation) = weak.upgrade() {
                            conversation.composer.set_reply((id, author));
                        }
                    },
                )
            }
        };
        let child = match &*row {
            Row::Message(item) if selecting => self.checkable(child, Some(item)),
            Row::Recording { .. } if selecting => self.checkable(child, None),
            _ => child,
        };
        list_row.set_child(Some(&child));
        list_row.upcast()
    }

    /// The keyboard comes to the messages from outside: onto one in view, the last from the box
    /// and the first from above, so the view stays. The list alone would take the very first or
    /// the very last message and scroll there.
    fn focus_in_view(&self, direction: gtk::DirectionType) -> bool {
        let height = self.scroller.height() as f32;
        let rows = self.rows_in_view();
        let whole = |(row, top): &&(gtk::ListBoxRow, f32)| {
            *top >= 0.0 && *top + row.height() as f32 <= height
        };
        let backward = matches!(
            direction,
            gtk::DirectionType::TabBackward | gtk::DirectionType::Up | gtk::DirectionType::Left
        );
        let chosen = if backward {
            rows.iter().rev().find(whole).or(rows.last())
        } else {
            rows.iter().find(whole).or(rows.first())
        };
        // Forward, so the row itself takes the focus and not a control in it.
        chosen.is_some_and(|(row, _)| row.child_focus(gtk::DirectionType::TabForward))
    }

    /// A channel whose newest posts come first: they are on top, older ones load at the bottom
    /// and the box sits above them, as Rusty Teams' Posts feed.
    fn newest_on_top(&self) -> bool {
        self.post_order.get() == ChannelPostOrder::NewestFirst
            && self
                .target
                .borrow()
                .as_ref()
                .is_some_and(|target| target.channel && target.thread_root.is_none())
            && !self.threads.get()
    }

    /// Where the newest messages are, so the view stays there.
    fn at_rest(&self, adjustment: &gtk::Adjustment) -> bool {
        if self.newest_on_top() {
            adjustment.value() <= STICK_SLACK
        } else {
            adjustment.value() >= adjustment.upper() - adjustment.page_size() - STICK_SLACK
        }
    }

    /// The edge that loads older messages when reached.
    fn older_edge(&self) -> gtk::PositionType {
        if self.newest_on_top() {
            gtk::PositionType::Bottom
        } else {
            gtk::PositionType::Top
        }
    }

    /// The box above a channel's posts when the newest come first, else below the messages.
    /// The message box, or why there is none: an archived team, a moderated channel.
    fn show_lock(&self, target: &Target) {
        let reply = target.thread_root.is_some();
        let sidebar = if target.channel {
            self.context.backend.store.sidebar().unwrap_or_default()
        } else {
            store::Sidebar::default()
        };
        let team = sidebar
            .teams
            .iter()
            .find(|team| team.channels.iter().any(|channel| channel.id == target.id));
        let access = team
            .map(|team| team.channel_access(&target.id))
            .unwrap_or_default();
        let lock = if reply {
            access.reply_lock
        } else {
            access.post_lock
        };
        self.locked
            .set_label(&lock.map(|lock| lock_text(lock, reply)).unwrap_or_default());
        self.locked.set_visible(lock.is_some());
        // Replies to the posts of a channel go through its one box: only a lock of both hides it.
        let writes =
            lock.is_none() || (!reply && !self.threads.get() && access.reply_lock.is_none());
        self.composer.widget.set_visible(writes);
    }

    /// The team or channel changed: archived, restored, or who can write.
    pub fn access_changed(&self) {
        if let Some(target) = self.target() {
            self.show_lock(&target);
        }
    }

    fn place_composer(&self) {
        let parts: [&gtk::Widget; 4] = [
            self.scroller.upcast_ref(),
            self.typing_clamp.upcast_ref(),
            self.upload.upcast_ref(),
            self.composer.widget.upcast_ref(),
        ];
        let order: Vec<&gtk::Widget> = if self.newest_on_top() {
            vec![parts[3], parts[2], parts[1], parts[0]]
        } else {
            parts.to_vec()
        };
        let mut previous: Option<&gtk::Widget> = Some(self.pin_bar.widget.upcast_ref());
        for part in order {
            self.widget.reorder_child_after(part, previous);
            previous = Some(part);
        }
    }

    /// Preferences › Chats and Channels: an open channel shows its posts in the new order.
    pub fn set_post_order(&self, order: ChannelPostOrder) {
        if self.post_order.replace(order) == order {
            return;
        }
        let channel = self
            .target
            .borrow()
            .as_ref()
            .is_some_and(|target| target.channel && target.thread_root.is_none());
        if !channel {
            return;
        }
        self.place_composer();
        self.stick.set(true);
        self.anchor.set(None);
        self.rebuild();
    }

    /// After the list grew: stay with the newest messages, or keep the reading position when
    /// older messages came in above.
    ///
    /// GTK reports the new height while it lays out the list, and a value set then does not
    /// move the view until something else changes size; so the value is set after the layout.
    fn settle(&self, adjustment: &gtk::Adjustment) {
        let from_bottom = match self.anchor.take() {
            Some(from_bottom) => Some(from_bottom),
            None if self.stick.get() => None,
            None => return,
        };
        let adjustment = adjustment.clone();
        let top = from_bottom.is_none() && self.newest_on_top();
        glib::idle_add_local_once(move || {
            if top {
                adjustment.set_value(0.0);
                return;
            }
            let from_bottom = from_bottom.unwrap_or_else(|| adjustment.page_size());
            adjustment.set_value(adjustment.upper() - from_bottom);
        });
    }

    /// The conversation is gone from the lists. What was typed stays while this window does,
    /// should it come back, but is not counted as unsent.
    pub fn leave(&self) {
        let answers = self.answers();
        if let Some(target) = self.target.take() {
            let draft = self.composer.draft_body();
            self.drafts.borrow_mut().remove(&target.key());
            if !draft.is_empty() {
                self.drafts.borrow_mut().insert(target.key(), draft);
                let mut replies = self.unsent_replies.borrow_mut();
                replies.insert(target.key(), answers);
            }
            self.forget_drafts(&target.id);
        }
        self.composer.reset();
        self.share_next(false);
    }

    /// The texts for a conversation that is gone, and for its threads.
    pub fn forget_drafts(&self, conversation_id: &str) {
        let threads = super::thread_key(conversation_id, Some(""));
        let mut gone = self.gone_drafts.borrow_mut();
        self.drafts.borrow_mut().retain(|key, body| {
            let of_it = key == conversation_id || key.starts_with(&threads);
            if of_it {
                gone.insert(key.clone(), body.clone());
            }
            !of_it
        });
        self.unsent_files
            .borrow_mut()
            .retain(|key, _| key != conversation_id && !key.starts_with(&threads));
    }

    /// The open conversation got another name or other people.
    pub fn retitle(&self, title: &str, subtitle: &str) {
        if let Some(target) = self.target.borrow_mut().as_mut() {
            target.title = title.to_owned();
            target.subtitle = subtitle.to_owned();
        }
    }

    pub fn target(&self) -> Option<Target> {
        self.target.borrow().clone()
    }

    /// The unsent drafts with their files, the open conversation's box included, kept across a switch of
    /// organization.
    pub fn drafts(&self) -> Drafts {
        let mut drafts = self.drafts.borrow().clone();
        let mut replies = self.unsent_replies.borrow().clone();
        let mut files = self.unsent_files.borrow().clone();
        if let Some(target) = self.target.borrow().as_ref() {
            let draft = self.composer.draft_body();
            if !draft.is_empty() {
                drafts.insert(target.key(), draft);
                replies.insert(target.key(), self.answers());
            }
            let attached = self.composer.attached();
            if !attached.is_empty() {
                files.insert(target.key(), attached);
            }
        }
        for key in files.keys() {
            drafts.entry(key.clone()).or_default();
        }
        drafts
            .into_iter()
            .map(|(key, body)| {
                let reply = replies.remove(&key).unwrap_or_default();
                let files = files.remove(&key).unwrap_or_default();
                (key, (body, reply, files))
            })
            .collect()
    }

    pub fn set_drafts(&self, drafts: Drafts) {
        let (mut bodies, mut replies) = (HashMap::new(), HashMap::new());
        let mut attached = HashMap::new();
        for (key, (body, reply, files)) in drafts {
            if !files.is_empty() {
                attached.insert(key.clone(), files);
            }
            if !body.is_empty() {
                replies.insert(key.clone(), reply);
                bodies.insert(key, body);
            }
        }
        *self.unsent_files.borrow_mut() = attached;
        *self.drafts.borrow_mut() = bodies;
        *self.unsent_replies.borrow_mut() = replies;
    }

    /// What the text in the box answers, or during an edit the text waiting behind it.
    fn answers(&self) -> ReplyTo {
        if self.composer.is_editing() {
            let key = self.target().map(|target| target.key());
            let replies = self.unsent_replies.borrow();
            return key
                .and_then(|key| replies.get(&key).cloned())
                .unwrap_or_default();
        }
        ReplyTo {
            thread_root_id: self.composer.thread_root(),
            quote_ids: self.composer.quoted(),
            share_in_main: self.share_in_main.get(),
        }
    }

    pub fn open(self: &Rc<Self>, target: Target) {
        if let Some(previous) = self.target.borrow().as_ref() {
            // While editing, the draft is what was in the box before, not the edited message.
            let draft = self.composer.draft_body();
            let mut drafts = self.drafts.borrow_mut();
            let answers = self.answers();
            let mut replies = self.unsent_replies.borrow_mut();
            if draft.is_empty() {
                drafts.remove(&previous.key());
                replies.remove(&previous.key());
            } else {
                drafts.insert(previous.key(), draft);
                replies.insert(previous.key(), answers);
            }
            let files = self.composer.attached();
            if !files.is_empty() {
                self.unsent_files.borrow_mut().insert(previous.key(), files);
            }
        }
        self.composer.reset();
        // Where a reply goes is chosen for one thread, not for the next.
        self.share_next(false);
        // An upload of another conversation shows there again with its next step.
        self.hide_upload();
        self.typing_sent.set(None);
        self.set_typing(None);
        let draft = self.drafts.borrow().get(&target.key()).cloned();
        let draft = draft.or_else(|| self.gone_drafts.borrow_mut().remove(&target.key()));
        self.composer.set_body(&draft.unwrap_or_default());
        let unsent = self.unsent_files.borrow_mut().remove(&target.key());
        if let Some(files) = unsent {
            self.composer.restore_files(files);
        }
        self.composer
            .set_placeholder(&match (target.channel, &target.thread_root) {
                (_, Some(_)) => gettext("Reply"),
                (true, None) => gettext("Start a post"),
                (false, None) => gettext("Type a message"),
            });
        self.limit.set(PAGE);
        self.gap_asked.set(None);
        self.stick.set(true);
        self.anchor.set(None);
        self.end_selection();
        // A different conversation replaces every row. Out of them first: GTK would hand the focus
        // to the first of the new rows before the box takes it, and the view would go there.
        if self.focused_row().is_some() {
            self.composer.focus();
        }
        self.model.remove_all();
        self.rows.borrow_mut().clear();
        // A recording belongs to the chat it was started in, and waits there.
        self.composer.recorder.show_chat(&target.id);
        // A voice message goes to a chat, not into its thread.
        self.composer
            .allow_voice(!target.channel && target.thread_root.is_none());
        self.composer.allow_schedule(self.can_schedule(&target));
        self.composer
            .set_busy(self.scheduling.borrow().contains(&target.id));
        self.show_waiting(0);
        self.threads.set(self.has_threads(&target));
        let chat = self.context.backend.store.chat(&target.id);
        let chat = chat.ok().flatten().filter(|_| self.threads.get());
        self.read_until.set(chat.and_then(|chat| chat.last_read_at));
        *self.target.borrow_mut() = Some(target.clone());
        self.show_lock(&target);
        self.place_composer();
        // Not the pins of the conversation before, should this one not be readable.
        self.pin_bar.show(Vec::new());
        if self.newest_on_top() {
            // The place in the conversation before would count as scrolled away from the top.
            self.scroller.vadjustment().set_value(0.0);
            self.stick.set(true);
        }
        self.reload();
        let unsent = self.unsent_replies.borrow_mut().remove(&target.key());
        if let Some(reply) = unsent {
            self.answer_again(&reply);
        }
        self.read_scheduled();
        self.read_pins();
        self.context.backend.send(match target.thread_root {
            Some(root_id) => Command::OpenThread {
                channel_id: target.id,
                root_id,
            },
            None => Command::Open(target.id),
        });
        // After the click that opened the chat has finished, or focus stays on the list row.
        let composer = Rc::downgrade(&self.composer);
        glib::idle_add_local_once(move || {
            if let Some(composer) = composer.upgrade() {
                composer.focus();
            }
        });
    }

    /// Reads the open conversation from the cache again and updates the rows that changed.
    /// Gives how many messages it read: fewer than the limit means the cache has no more.
    pub fn reload(&self) -> usize {
        let Some(target) = self.target.borrow().clone() else {
            return 0;
        };
        let store = &self.context.backend.store;
        let records = match &target.thread_root {
            // One post and its replies.
            Some(root) => store.thread_messages(&target.id, root),
            None => store.messages(&target.id, None, self.limit.get()),
        };
        let records = match records {
            Ok(records) => records,
            Err(error) => {
                log::warn!("messages not read from the cache: {error}");
                return 0;
            }
        };
        let read = records.len();
        // The messages behind a gap, which are not shown.
        let mut behind = HashSet::new();
        let records = if target.channel {
            records
        } else {
            let ids: Vec<String> = records.iter().map(|r| r.message_id.clone()).collect();
            let records = self.without_gap(&target.id, records);
            if records.len() < read {
                behind.extend(ids);
                for record in &records {
                    behind.remove(&record.message_id);
                }
            }
            records
        };
        let me = self.context.me();
        // The layout of a channel can change while it is open.
        let threads = self.has_threads(&target);
        if self.threads.replace(threads) != threads {
            self.place_composer();
        }
        let shared = if threads {
            let store = &self.context.backend.store;
            store.shared_reply_ids(&target.id).unwrap_or_default()
        } else {
            HashSet::new()
        };
        let mut rows = if target.channel && threads {
            rows::threaded_rows(
                &records,
                &shared,
                me.as_deref(),
                rows::today(),
                Clock::current(),
                |root, newest| self.thread_is_new(&target, root, newest),
            )
        } else if target.channel && !self.pane {
            rows::channel_rows(
                &records,
                me.as_deref(),
                rows::today(),
                self.post_order.get(),
                Clock::current(),
            )
        } else {
            let mut rows = if threads {
                rows::threaded_rows(
                    &records,
                    &shared,
                    me.as_deref(),
                    rows::today(),
                    Clock::current(),
                    |root, newest| self.thread_is_new(&target, root, newest),
                )
            } else {
                rows::chat_rows(&records, me.as_deref(), rows::today(), Clock::current())
            };
            let backend = &self.context.backend;
            rows::add_receipts(&mut rows, |id| {
                records
                    .iter()
                    .find(|record| record.message_id == id)
                    .map_or(teams_core::ReceiptState::Unknown, |record| {
                        backend.receipt(record)
                    })
            });
            rows
        };
        rows::name_forwards(&mut rows, |user_ids| {
            store.display_names(user_ids).unwrap_or_default()
        });
        self.show_marks(&target, &records, &mut rows);
        // Checked messages deleted or gone meanwhile would not be forwarded: out of the count,
        // before their rows are made again.
        let pruned = self.selection.borrow_mut().as_mut().map(|selection| {
            selection.drop_gone(&rows);
            selection.image_count(&rows)
        });
        if let Some(images) = pruned {
            self.selected_images.set(images);
        }
        let adjustment = self.scroller.vadjustment();
        let from_bottom = adjustment.upper() - adjustment.value();
        // Newest on top, rows change anywhere (a post with a new reply moves up, older posts
        // come in below): the rows in view stay where they are on screen.
        let in_view = if self.newest_on_top() && !self.stick.get() {
            self.rows_in_view()
        } else {
            Vec::new()
        };
        let mut focused = self.focused_row();
        if !behind.is_empty() {
            let view_gone = {
                let rows = self.rows.borrow();
                let in_view = self.rows_in_view();
                let in_view = in_view
                    .iter()
                    .filter_map(|(row, _)| rows.get(usize::try_from(row.index()).ok()?));
                rows::all_behind_gap(in_view, &behind)
            };
            if view_gone {
                // Nothing of what was read is left: on to the newest messages.
                self.stick.set(true);
                self.anchor.set(None);
            }
            if let Some(focused) = &mut focused {
                focused.index =
                    rows::index_at_gap(&focused.shown, focused.index, &behind, view_gone);
            }
        }
        let (prefix, suffix) = splice_diff(&self.model, &mut self.rows.borrow_mut(), rows);
        self.focus_again(focused);
        if pruned.is_some() {
            self.update_selection();
        }
        if !in_view.is_empty() {
            self.keep_in_view(in_view);
        } else if !self.stick.get() && suffix > 0 && prefix <= 1 {
            // Rows added above the reading position (older messages): keep what the user reads
            // in place. Changes further down leave the top where it is anyway.
            self.hold(from_bottom);
        }
        read
    }

    /// A chat's messages without those behind a gap. When few are left, the view may be too
    /// short to scroll up for more: the next page is asked for here, once for each gap. A page
    /// that failed is asked for again with the next change or connection.
    fn without_gap(
        &self,
        chat_id: &str,
        records: Vec<store::MessageRecord>,
    ) -> Vec<store::MessageRecord> {
        let backend = &self.context.backend;
        let (read, gap) = (records.len(), history::gap(&backend.store, chat_id));
        let records = teams_core::without_islands(records, gap);
        let few = records.len() < read.min(PAGE);
        if few && self.gap_asked.replace(gap) != gap {
            let (sender, loaded) = async_channel::bounded(1);
            backend.send(Command::LoadOlder {
                conversation_id: chat_id.to_owned(),
                loaded: Some(sender),
            });
            let asked = self.gap_asked.clone();
            glib::spawn_future_local(async move {
                // Unanswered when the page failed.
                if loaded.recv().await.is_err() && asked.get() == gap {
                    asked.set(None);
                }
            });
        }
        records
    }

    /// Keeps the view this far from the end while the changed rows get their sizes.
    fn hold(&self, from_bottom: f64) {
        self.anchor.set(Some(from_bottom));
        let anchor = self.anchor.clone();
        glib::timeout_add_local_once(ANCHOR_WINDOW, move || anchor.set(None));
    }

    /// The clock went from 24 to 12 hours or back: every message is made again, and what the
    /// user reads stays in place.
    pub fn clock_changed(&self) {
        let adjustment = self.scroller.vadjustment();
        let from_bottom = adjustment.upper() - adjustment.value();
        self.reload();
        if !self.stick.get() {
            self.hold(from_bottom);
        }
    }

    /// The rows on screen, each with how far its top is below the view's top.
    fn rows_in_view(&self) -> Vec<(gtk::ListBoxRow, f32)> {
        let zero = gtk::graphene::Point::zero();
        let place = |widget: &gtk::Widget| {
            widget
                .compute_point(&self.scroller, &zero)
                .map(|point| point.y())
        };
        let (Some(list_top), height) = (place(self.list.upcast_ref()), self.scroller.height())
        else {
            return Vec::new();
        };
        let Some(first) = self.list.row_at_y((-list_top).max(0.0) as i32) else {
            return Vec::new();
        };
        (first.index()..)
            .map_while(|index| self.list.row_at_index(index))
            .map_while(|row| {
                let top = place(row.upcast_ref())?;
                (top < height as f32).then_some((row, top))
            })
            .collect()
    }

    /// After the next layout, scrolls so the first of these rows still listed is where it was.
    /// A row whose post changed is a new row; the next one holds the place then. Not when the
    /// view was scrolled meanwhile (a found message shown, the user).
    fn keep_in_view(&self, rows: Vec<(gtk::ListBoxRow, f32)>) {
        let scroller = self.scroller.clone();
        let value = scroller.vadjustment().value();
        let laid_out = Cell::new(false);
        // The first tick comes before the layout of the changed list, the second after it.
        self.list.add_tick_callback(move |_, _| {
            if !laid_out.replace(true) {
                return glib::ControlFlow::Continue;
            }
            if scroller.vadjustment().value() != value {
                return glib::ControlFlow::Break;
            }
            let zero = gtk::graphene::Point::zero();
            let moved = rows.iter().find_map(|(row, before)| {
                row.parent()?;
                let now = row.compute_point(&scroller, &zero)?.y();
                Some(f64::from(now - before))
            });
            if let Some(moved) = moved.filter(|moved| moved.abs() >= 1.0) {
                let adjustment = scroller.vadjustment();
                adjustment.set_value(adjustment.value() + moved);
            }
            glib::ControlFlow::Break
        });
    }

    /// Notes where the keyboard focus goes in the window, for `focus_again`.
    fn follow_focus(self: &Rc<Self>) {
        let followed: RefCell<Option<(glib::WeakRef<gtk::Window>, glib::SignalHandlerId)>> =
            RefCell::default();
        let weak = Rc::downgrade(self);
        self.list.connect_root_notify(move |list| {
            if let Some((window, handler)) = followed.take()
                && let Some(window) = window.upgrade()
            {
                window.disconnect(handler);
            }
            let Some(window) = list.root().and_downcast::<gtk::Window>() else {
                return;
            };
            let weak = weak.clone();
            let handler = window.connect_focus_widget_notify(move |window| {
                let (Some(conversation), Some(focus)) =
                    (weak.upgrade(), GtkWindowExt::focus(window))
                else {
                    return;
                };
                let trail = &conversation.focus;
                trail.last.set(Some(&focus));
                let in_menu = focus.is_ancestor(&conversation.list)
                    && focus.ancestor(gtk::Popover::static_type()).is_some();
                if !in_menu {
                    trail.outside_menus.set(Some(&focus));
                }
            });
            followed.replace(Some((window.downgrade(), handler)));
        });
    }

    /// The row the keyboard focus is in: on it, in its text, its buttons or a menu opened there.
    fn focused_row(&self) -> Option<FocusedRow> {
        let focus = self
            .list
            .root()?
            .focus()
            .or_else(|| self.focus.last.upgrade())?;
        let widget = std::iter::successors(Some(focus), |widget| widget.parent())
            .find(|widget| widget.parent().as_ref() == Some(self.list.upcast_ref()))
            .and_downcast::<gtk::ListBoxRow>()?;
        let index = usize::try_from(widget.index()).ok()?;
        let rows = self.rows.borrow();
        let shown = rows.get(index)?.clone();
        Some(FocusedRow {
            widget,
            shown,
            below: rows.get(index + 1).cloned(),
            index,
        })
    }

    /// After rows changed: when the focused one went, the focus goes where `rows::focus_after`
    /// says. Left alone, GTK hands it to the first message a moment later, and the view jumps to
    /// the top of the history. A row that stayed keeps the focus, its open menu and the text
    /// marked in it.
    fn focus_again(&self, focused: Option<FocusedRow>) {
        let Some(focused) = focused else {
            return;
        };
        // Not hidden meanwhile, as the box is while messages are checked for a forward.
        let before = self
            .focus
            .outside_menus
            .upgrade()
            .filter(|widget| widget.root().is_some() && widget.is_visible());
        let after = rows::focus_after(
            // -1 once it is out of the list.
            usize::try_from(focused.widget.index()).ok(),
            before.is_some(),
            &self.rows.borrow(),
            &focused.shown,
            focused.below.as_ref(),
            focused.index,
        );
        match (after, before) {
            (FocusAfter::Stays, _) => {}
            // On the window: the widget's own `grab_focus` would mark all its text.
            (FocusAfter::Before, before) => {
                if let Some(root) = self.list.root() {
                    root.set_focus(before.as_ref());
                }
            }
            (FocusAfter::Row(index), _) => {
                // The list scrolls to a row that takes the focus, but these rows are not laid
                // out yet: it would take their place for the top of the history.
                self.list.set_adjustment(None::<&gtk::Adjustment>);
                let taken = self
                    .list
                    .row_at_index(index as i32)
                    .is_some_and(|row| row.child_focus(gtk::DirectionType::TabForward));
                self.list.set_adjustment(Some(&self.scroller.vadjustment()));
                if !taken {
                    self.composer.focus();
                }
            }
            (FocusAfter::MessageBox, _) => self.composer.focus(),
        }
    }

    /// How far a file of the message being sent has uploaded.
    pub fn show_upload(&self, file: &str, percent: u8) {
        self.upload_label
            .set_label(&tr!("Uploading “{file}”…", file = file));
        self.upload_bar
            .set_fraction(f64::from(percent.min(100)) / 100.0);
        self.uploaded.set(percent >= 100);
        self.upload.set_visible(true);
    }

    /// Called when the conversation's messages change: once every file is up, the message is
    /// sent, and the bar goes. A message arriving in between leaves it.
    pub fn message_shown(&self) {
        if self.uploaded.get() {
            self.hide_upload();
        }
    }

    pub fn hide_upload(&self) {
        self.upload.set_visible(false);
        self.uploaded.set(false);
    }

    /// Shows a message found by search: older pages come from the cache until it is among the
    /// rows, then the view scrolls to it and marks it for a moment.
    /// False when the message is not in the cache (or too far back).
    pub fn reveal(self: &Rc<Self>, message_id: &str) -> bool {
        // A reply is in its thread, not among these messages.
        let reply = self.record(message_id).is_some_and(|(target, record)| {
            let store = &self.context.backend.store;
            let shared = store.shared_reply_ids(&target.id).unwrap_or_default();
            rows::thread_of(&record).is_some() && !shared.contains(message_id)
        });
        if reply && self.show_thread(message_id) {
            return true;
        }
        let holds = |row: &Row| match row {
            Row::Message(item) => item.id == message_id,
            Row::Post { root, replies } => {
                root.id == message_id || replies.iter().any(|reply| reply.id == message_id)
            }
            _ => false,
        };
        // Reading further up: new rows must not pull the view back down.
        let (stick, limit) = (self.stick.replace(false), self.limit.get());
        let give_up = || {
            self.stick.set(stick);
            self.limit.set(limit);
            self.reload();
            false
        };
        let index = loop {
            if let Some(index) = self.rows.borrow().iter().position(holds) {
                break index;
            }
            if self.limit.get() >= REVEAL_LIMIT {
                return give_up();
            }
            self.limit.set(self.limit.get() + PAGE);
            // Fewer than asked for: the cache has nothing older.
            if self.reload() < self.limit.get() && !self.rows.borrow().iter().any(holds) {
                return give_up();
            }
        };
        self.anchor.set(None);
        let Some(row) = self.list.row_at_index(index as i32) else {
            return give_up();
        };
        if let Some(viewport) = self.scroller.child().and_downcast::<gtk::Viewport>() {
            let scroll = gtk::ScrollInfo::new();
            scroll.set_enable_horizontal(false);
            viewport.scroll_to(&row, Some(scroll));
        }
        row.add_css_class("found");
        let found = row.downgrade();
        let row = row.downgrade();
        glib::timeout_add_local_once(std::time::Duration::from_secs(3), move || {
            if let Some(row) = row.upgrade() {
                row.remove_css_class("found");
            }
        });
        // Rows above it can still change height once laid out at their width: it is shown
        // again then. A message already in sight does not move the view, and only a move updates
        // `stick`: once laid out, it is whether the view is at the newest messages, as always.
        let weak = Rc::downgrade(self);
        glib::timeout_add_local_once(std::time::Duration::from_millis(300), move || {
            if let Some(conversation) = weak.upgrade() {
                if let Some(row) = found.upgrade()
                    && let Some(viewport) = conversation
                        .scroller
                        .child()
                        .and_downcast::<gtk::Viewport>()
                {
                    let scroll = gtk::ScrollInfo::new();
                    scroll.set_enable_horizontal(false);
                    viewport.scroll_to(&row, Some(scroll));
                }
                let adjustment = conversation.scroller.vadjustment();
                conversation.stick.set(conversation.at_rest(&adjustment));
            }
        });
        true
    }

    /// Builds the rows again for new pictures; skipped while the user reads further up, where
    /// a rebuild would move the text.
    pub fn redraw(&self) {
        if !self.stick.get() {
            return;
        }
        self.rebuild();
    }

    /// Makes every row again from the cache.
    fn rebuild(&self) {
        let focused = self.focused_row();
        self.model.remove_all();
        self.rows.borrow_mut().clear();
        self.reload();
        self.focus_again(focused);
    }

    /// A message that could not be sent goes back into the composer, unless the user is already
    /// writing something else there.
    /// Its files are attached again, at once or when the conversation opens.
    /// `conversation`: the key of its target. Whether the text is there again: what was typed
    /// since stays.
    pub fn restore_unsent(&self, conversation: &str, body: &Body, files: Vec<Attachment>) -> bool {
        let open = self
            .target
            .borrow()
            .as_ref()
            .is_some_and(|target| target.key() == conversation);
        if open {
            if self.composer.is_editing() {
                return self.composer.put_behind_edit(body, files);
            }
            let free = self.composer.text().trim().is_empty();
            if free {
                self.composer.set_body(body);
            }
            self.composer.add_files(files);
            free
        } else {
            let mut drafts = self.drafts.borrow_mut();
            let free = !drafts.contains_key(conversation);
            if free {
                drafts.insert(conversation.to_owned(), body.clone());
            }
            if !files.is_empty() {
                self.unsent_files
                    .borrow_mut()
                    .entry(conversation.to_owned())
                    .or_default()
                    .extend(files);
            }
            free
        }
    }

    /// A text that came back answers again what it answered, now or when its conversation opens.
    pub fn restore_reply(&self, conversation: &str, reply: ReplyTo) {
        let open = self.target().is_some_and(|open| open.key() == conversation);
        if open && !self.composer.is_editing() {
            self.answer_again(&reply);
        } else {
            let mut replies = self.unsent_replies.borrow_mut();
            replies.insert(conversation.to_owned(), reply);
        }
    }

    /// A message that came back during the edit is in the box now.
    fn edit_ended(&self) {
        let Some(key) = self.target().map(|target| target.key()) else {
            return;
        };
        let waiting = self.unsent_replies.borrow_mut().remove(&key);
        if let Some(reply) = waiting {
            self.answer_again(&reply);
        }
    }

    fn answer_again(&self, reply: &ReplyTo) {
        self.composer.end_reply();
        for id in &reply.quote_ids {
            self.reply(id);
        }
        // A reply to a post without a quote: without its post it would go out as a new one.
        let in_box = self
            .target()
            .is_some_and(|target| target.thread_root.is_none());
        if let Some(root) = reply.thread_root_id.as_deref().filter(|_| in_box)
            && self.composer.thread_root().as_deref() != Some(root)
        {
            let post = self.record(root).and_then(|(_, post)| post.sender_name);
            let author = post.unwrap_or_else(|| gettext("Unknown"));
            self.composer.set_reply((root.to_owned(), author));
        }
        self.share_next(reply.share_in_main);
    }

    fn load_older(&self) {
        let Some(target) = self.target.borrow().clone() else {
            return;
        };
        let adjustment = self.scroller.vadjustment();
        if adjustment.upper() <= adjustment.page_size() {
            return;
        }
        // A thread is read whole.
        if self.rows.borrow().is_empty() || target.thread_root.is_some() {
            return;
        }
        self.limit.set(self.limit.get() + PAGE);
        self.reload();
        self.context.backend.send(Command::LoadOlder {
            conversation_id: target.id,
            loaded: None,
        });
    }

    /// Remind Me at one of Teams' times, or at a picked one ("custom").
    fn remind(self: &Rc<Self>, message_id: String, key: &str) {
        // Read now: another conversation can open behind the dialog.
        let Some((target, record)) = self.record(&message_id) else {
            return;
        };
        if let Some(choice) = crate::reminders::Choice::from_key(key) {
            let at = choice.at(chrono::Local::now());
            self.set_reminder(crate::reminders::on_message(&record, target.channel, at));
            return;
        }
        let weak = Rc::downgrade(self);
        super::scheduled::ask(
            &self.widget,
            &gettext("Remind Me"),
            &gettext("Teams reminds you of the message at this time."),
            &gettext("Set Reminder"),
            move |at| match (weak.upgrade(), at) {
                (Some(conversation), Some(at)) => conversation
                    .set_reminder(crate::reminders::on_message(&record, target.channel, at)),
                (Some(conversation), None) => conversation.toast(&time_passed()),
                _ => {}
            },
        );
    }

    fn set_reminder(self: &Rc<Self>, reminder: store::ReminderRecord) {
        let at = reminder.remind_at;
        let (weak, context) = (Rc::downgrade(self), self.context.clone());
        glib::spawn_future_local(async move {
            let outcome = context.backend.set_reminder(reminder).await;
            let Some(conversation) = weak.upgrade() else {
                return;
            };
            match outcome {
                // One for now shows by itself.
                Ok(()) if at <= chrono::Utc::now() => {}
                Ok(()) => conversation.toast(&tr!(
                    "Reminder: {time}",
                    time = crate::reminders::when(at, Clock::current())
                )),
                Err(reason) => {
                    log::warn!("reminder not set: {reason}");
                    conversation.toast(&gettext("Couldn't change the reminder."));
                }
            }
        });
    }

    fn remove_reminder(self: &Rc<Self>, message_id: String) {
        let Some(chat) = self
            .target
            .borrow()
            .as_ref()
            .map(|target| target.id.clone())
        else {
            return;
        };
        let (weak, context) = (Rc::downgrade(self), self.context.clone());
        glib::spawn_future_local(async move {
            let outcome = context
                .backend
                .end_reminder(&chat, &message_id, false)
                .await;
            if let (Err(reason), Some(conversation)) = (outcome, weak.upgrade()) {
                log::warn!("reminder not removed: {reason}");
                conversation.toast(&gettext("Couldn't change the reminder."));
            }
        });
    }

    /// Your notes have nobody to pin for.
    fn has_pins(&self, target: &Target) -> bool {
        self.context.backend.capabilities().marks
            && !target.id.starts_with(crate::calls::NOTES_PREFIX)
    }

    /// Reads from Teams what is pinned here now.
    pub fn read_pins(&self) {
        let target = self.target.borrow().clone();
        let Some(target) = target.filter(|target| !self.pane && self.has_pins(target)) else {
            return;
        };
        let context = self.context.clone();
        glib::spawn_future_local(async move {
            if let Err(reason) = context.backend.sync_pins(&target.id).await {
                log::info!("pinned messages not read: {reason}");
            }
        });
    }

    /// The marks on the messages, and the bar with the pinned ones.
    fn show_marks(&self, target: &Target, records: &[MessageRecord], rows: &mut [Row]) {
        let backend = &self.context.backend;
        if !backend.capabilities().marks {
            return;
        }
        let saved = backend.saved_messages().unwrap_or_default();
        let saved: HashSet<&str> = saved
            .iter()
            .filter(|one| one.conversation_id == target.id)
            .map(|one| one.message_id.as_str())
            .collect();
        let pins = if self.has_pins(target) {
            backend.pinned_messages(&target.id)
        } else {
            Vec::new()
        };
        // Teams pins a channel's posts, not the replies.
        let replies: HashSet<&str> = records
            .iter()
            .filter(|record| target.channel && rows::thread_of(record).is_some())
            .map(|record| record.message_id.as_str())
            .collect();
        rows::add_marks(rows, |id| {
            let pinnable = self.has_pins(target) && !replies.contains(id);
            let pinned = pins.iter().any(|pin| pin.message_id == id);
            (saved.contains(id), pinnable.then_some(pinned))
        });
        // The bar stands over a whole conversation, not over one thread of it.
        if self.pane || target.thread_root.is_some() {
            return;
        }
        let pinned = pins.into_iter().map(|pin| {
            let record = backend.pinned_message(&target.id, &pin.message_id);
            Pinned {
                author: record.as_ref().and_then(|one| one.sender_name.clone()),
                text: record
                    .map(|record| rows::excerpt(&record))
                    .filter(|text| !text.is_empty())
                    .unwrap_or_else(|| gettext("Pinned message")),
                message_id: pin.message_id,
            }
        });
        let focused = self.pin_bar.widget.focus_child().is_some();
        self.pin_bar.show(pinned.collect());
        if focused && !self.pin_bar.widget.is_visible() {
            self.composer.focus();
        }
    }

    fn show_pinned(self: &Rc<Self>, message_id: &str) {
        if self.reveal(message_id) {
            return;
        }
        // Not loaded here: the main window fetches it, also for a call's chat.
        if let Some(id) = self.open_id() {
            let message = (id.as_str(), message_id).to_variant();
            let _ = self
                .widget
                .activate_action("app.open-pinned", Some(&message));
        }
    }

    /// Runs one change of a message's mark at a time; `failed` is the notice when it did not work.
    fn mark(
        self: &Rc<Self>,
        kind: &'static str,
        message_id: String,
        change: impl Future<Output = Result<(), String>> + 'static,
        failed: String,
        done: Option<String>,
    ) {
        let key = (kind, message_id);
        if !self.marking.borrow_mut().insert(key.clone()) {
            return;
        }
        self.pin_bar.set_busy(self.pinning());
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let outcome = change.await;
            let Some(conversation) = weak.upgrade() else {
                return;
            };
            conversation.marking.borrow_mut().remove(&key);
            // The bar shows what is pinned now before Unpin works again.
            conversation.reload();
            conversation.pin_bar.set_busy(conversation.pinning());
            match outcome {
                Ok(()) => {
                    if let Some(done) = done {
                        conversation.toast(&done);
                    }
                }
                Err(reason) => {
                    log::warn!("message not marked ({kind}): {reason}");
                    conversation.toast(&failed);
                }
            }
        });
    }

    fn pinning(&self) -> bool {
        let marking = self.marking.borrow();
        marking.iter().any(|(kind, _)| *kind == "pinned")
    }

    fn save(self: &Rc<Self>, message_id: String, saved: bool) {
        let Some((target, record)) = self.record(&message_id) else {
            return;
        };
        let backend = self.context.backend.clone();
        let known = backend.saved_message(&target.id, &message_id);
        let entry = known.unwrap_or_else(|| {
            marks::entry(&record, target.channel, rows::excerpt(&record), Utc::now())
        });
        let change = async move { backend.set_saved(entry, saved).await };
        let failed = super::saved::not_changed(saved);
        self.mark("saved", message_id, change, failed, None);
    }

    /// In a channel it asks first, as Teams does.
    fn pin(self: &Rc<Self>, message_id: String, pinned: bool) {
        let Some(target) = self.target.borrow().clone() else {
            return;
        };
        if !target.channel {
            let pins = self.context.backend.pinned_messages(&target.id);
            if pinned && pins.len() >= marks::MAX_PINNED {
                self.toast(&tr!(
                    "{count} messages are pinned, the most a chat can have. Unpin one first.",
                    count = marks::MAX_PINNED
                ));
                return;
            }
            self.set_pinned(target, message_id, pinned);
            return;
        }
        let (title, text, action) = if pinned {
            (
                gettext("Pin in Channel?"),
                gettext("The message will be pinned for everyone who views the channel."),
                gettext("Pin"),
            )
        } else {
            (
                gettext("Unpin This Message?"),
                gettext("The message will be unpinned for everyone who views the channel."),
                gettext("Unpin"),
            )
        };
        let alert = adw::AlertDialog::new(Some(&title), Some(&text));
        alert.add_responses(&[("cancel", &gettext("Cancel")), ("go", &action)]);
        alert.set_response_appearance("go", adw::ResponseAppearance::Suggested);
        alert.set_default_response(Some("go"));
        alert.set_close_response("cancel");
        let weak = Rc::downgrade(self);
        alert.connect_response(Some("go"), move |_, _| {
            if let Some(conversation) = weak.upgrade() {
                conversation.set_pinned(target.clone(), message_id.clone(), pinned);
            }
        });
        alert.present(Some(&self.widget));
    }

    fn set_pinned(self: &Rc<Self>, target: Target, message_id: String, pinned: bool) {
        let failed = match (target.channel, pinned) {
            (false, true) => gettext("Could not pin the message"),
            (false, false) => gettext("Could not unpin the message"),
            (true, true) => gettext("Could not pin the post"),
            (true, false) => gettext("Could not unpin the post"),
        };
        let done = target.channel.then(|| match pinned {
            true => gettext("Post pinned"),
            false => gettext("Post unpinned"),
        });
        let (backend, id) = (self.context.backend.clone(), message_id.clone());
        let change = async move { backend.set_pinned(&target.id, &id, pinned).await };
        self.mark("pinned", message_id, change, failed, done);
    }

    fn connect_schedule(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.composer.connect_schedule(move || {
            let Some(conversation) = weak.upgrade() else {
                return;
            };
            let Some(id) = conversation.open_id() else {
                return;
            };
            // Read now: another conversation can open behind the dialog.
            let body = conversation.composer.body();
            let weak = weak.clone();
            super::scheduled::ask(
                &conversation.widget,
                &gettext("Schedule Message"),
                &gettext("Teams sends it at this time, also when Conflux is closed."),
                &gettext("Schedule"),
                move |at| match (weak.upgrade(), at) {
                    (Some(conversation), Some(at)) => {
                        conversation.schedule(id.clone(), body.clone(), at)
                    }
                    (Some(conversation), None) => conversation.toast(&time_passed()),
                    _ => {}
                },
            );
        });
        let weak = Rc::downgrade(self);
        self.composer.waiting.connect_clicked(move |_| {
            if let Some(conversation) = weak.upgrade() {
                conversation.show_scheduled();
            }
        });
        // Messages leave the list at their time, and other clients change it.
        let weak = Rc::downgrade(self);
        glib::timeout_add_seconds_local(SCHEDULED_TICK, move || {
            let Some(conversation) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            if conversation.widget.is_mapped() {
                conversation.read_scheduled();
            }
            glib::ControlFlow::Continue
        });
    }

    fn open_id(&self) -> Option<String> {
        self.target
            .borrow()
            .as_ref()
            .map(|target| target.id.clone())
    }

    /// The box is emptied once Teams has the message, and only if it still holds it. Until then
    /// it can be neither sent nor scheduled again.
    fn schedule(self: &Rc<Self>, id: String, body: Body, at: chrono::DateTime<chrono::Utc>) {
        if !self.scheduling.borrow_mut().insert(id.clone()) {
            return;
        }
        self.composer
            .set_busy(self.open_id().is_some_and(|open| open == id));
        let weak = Rc::downgrade(self);
        let context = self.context.clone();
        glib::spawn_future_local(async move {
            let outcome = context.backend.schedule(&id, body.clone(), at).await;
            let Some(conversation) = weak.upgrade() else {
                return;
            };
            conversation.scheduling.borrow_mut().remove(&id);
            let here = conversation.open_id().as_ref() == Some(&id);
            if here {
                conversation.composer.set_busy(false);
            }
            match outcome {
                Ok(()) => {
                    if here {
                        conversation.composer.clear_sent(&body);
                    }
                    // What was typed since stays.
                    conversation
                        .drafts
                        .borrow_mut()
                        .retain(|chat, draft| *chat != id || *draft != body);
                    conversation.toast(&tr!(
                        "Scheduled for {time}",
                        time = crate::reminders::when(at, Clock::current())
                    ));
                    conversation.read_scheduled();
                }
                Err(reason) => {
                    conversation.toast(&tr!("Couldn't schedule: {error}", error = reason));
                }
            }
        });
    }

    /// The list as it is now, not as it was when the chat opened.
    fn show_scheduled(self: &Rc<Self>) {
        let Some(id) = self.open_id() else {
            return;
        };
        // A second click while the list is read would open it twice.
        self.composer.waiting.set_sensitive(false);
        let (weak, context) = (Rc::downgrade(self), self.context.clone());
        glib::spawn_future_local(async move {
            let waiting = context.backend.scheduled(&id).await;
            let Some(conversation) = weak.upgrade() else {
                return;
            };
            conversation.composer.waiting.set_sensitive(true);
            if conversation.open_id().as_ref() != Some(&id) {
                return;
            }
            let waiting = match waiting {
                Ok(waiting) => waiting,
                Err(reason) => {
                    log::warn!("scheduled messages not read: {reason}");
                    conversation.toast(&gettext("Could Not Load Scheduled Messages"));
                    return;
                }
            };
            conversation.show_waiting(waiting.len());
            if waiting.is_empty() {
                return;
            }
            let weak = weak.clone();
            super::scheduled::show(
                &conversation.context,
                &conversation.widget,
                &waiting,
                move |outcome| {
                    if let Some(conversation) = weak.upgrade() {
                        match outcome {
                            Ok(Change::Made) => {}
                            Ok(Change::TooLate) => conversation
                                .toast(&gettext("The time has passed. Check if it was sent.")),
                            Err(reason) => {
                                log::warn!("scheduled message not changed: {reason}");
                                conversation
                                    .toast(&gettext("Couldn't change the scheduled message."));
                            }
                        }
                        conversation.read_scheduled();
                    }
                },
            );
        });
    }

    fn show_waiting(&self, count: usize) {
        let button = &self.composer.waiting;
        button.set_label(&super::scheduled::count_label(count));
        button.set_visible(count > 0);
    }

    /// How many messages wait to be sent in the open chat.
    fn read_scheduled(self: &Rc<Self>) {
        let id = self
            .target
            .borrow()
            .as_ref()
            .filter(|target| self.can_schedule(target))
            .map(|target| target.id.clone());
        let Some(id) = id else {
            self.show_waiting(0);
            return;
        };
        let (weak, context) = (Rc::downgrade(self), self.context.clone());
        glib::spawn_future_local(async move {
            let waiting = context.backend.scheduled(&id).await;
            let Some(conversation) = weak
                .upgrade()
                .filter(|conversation| conversation.open_id().as_ref() == Some(&id))
            else {
                return;
            };
            match waiting {
                Ok(waiting) => conversation.show_waiting(waiting.len()),
                Err(reason) => log::warn!("scheduled messages not read: {reason}"),
            }
        });
    }

    /// Not channels (a post's subject and thread are not taken along) and not your notes, which
    /// Teams refuses.
    fn can_schedule(&self, target: &Target) -> bool {
        !target.channel
            && target.thread_root.is_none()
            && !target.id.starts_with(crate::calls::NOTES_PREFIX)
            && self.context.backend.capabilities().later
    }

    /// Record a Voice Message: the bar in place of the box, with the microphone of the calls. The
    /// demo records silence and leaves the real one alone.
    fn connect_voice(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.composer.connect_record(move || {
            let Some(conversation) = weak.upgrade() else {
                return;
            };
            let backend = &conversation.context.backend;
            let recording = if backend.demo {
                VoiceRecording::silence()
            } else {
                VoiceRecording::start(crate::calls::load_device(
                    &backend.store,
                    crate::calls::INPUT_KEY,
                ))
            };
            conversation.composer.recorder.start(recording);
        });
        let (sender, closer, reporter) = (
            Rc::downgrade(self),
            Rc::downgrade(self),
            Rc::downgrade(self),
        );
        self.composer.recorder.connect(
            move |chat, clip| {
                let (done, answer) = async_channel::bounded(1);
                if let Some(conversation) = sender.upgrade() {
                    if conversation.open_id().as_deref() == Some(chat) {
                        conversation.stick.set(true);
                    }
                    conversation.context.stop_keeping_unread(chat);
                    conversation.context.backend.send(Command::SendVoice {
                        conversation_id: chat.to_owned(),
                        clip,
                        done,
                    });
                }
                answer
            },
            move |shown| {
                if let Some(conversation) = closer.upgrade() {
                    conversation.composer.set_recording(shown);
                }
            },
            move |text| {
                if let Some(conversation) = reporter.upgrade() {
                    conversation.toast(text);
                }
            },
        );
    }

    fn send(&self, outgoing: Outgoing) -> bool {
        let Some(target) = self.target.borrow().clone() else {
            return false;
        };
        self.drafts.borrow_mut().remove(&target.key());
        self.typing_sent.set(None);
        let backend = &self.context.backend;
        if let Some(message_id) = outgoing.edit {
            backend.send(Command::Edit {
                conversation_id: target.id,
                message_id,
                body: outgoing.body,
            });
            return true;
        }
        self.stick.set(true);
        // A one-thread view replies to its post, whatever Reply was clicked in it.
        let thread_root = target.thread_root.or(outgoing.thread_root);
        self.context.stop_keeping_unread(&target.id);
        let command = match (target.channel, thread_root) {
            (true, None) => Command::Post {
                channel_id: target.id,
                body: outgoing.body,
                files: outgoing.files,
            },
            // A reply goes into its thread, and quotes its messages, as Teams' Reply does.
            (_, thread_root_id) => Command::Send {
                conversation_id: target.id,
                body: outgoing.body,
                thread_root_id,
                quote_ids: outgoing.quotes,
                share_in_main: self.share_in_main.get(),
                files: outgoing.files,
            },
        };
        backend.send(command);
        self.share_next(false);
        true
    }

    /// You type: Teams hears it at most every 20 seconds.
    fn typed(&self) {
        let Some(target) = self.target.borrow().clone() else {
            return;
        };
        let now = Instant::now();
        if !typing::send_due(self.typing_sent.get(), now) {
            return;
        }
        self.typing_sent.set(Some(now));
        // In a channel thread the signal goes to that thread.
        let thread_root_id = if target.channel {
            target.thread_root.or_else(|| self.composer.thread_root())
        } else {
            None
        };
        self.context.backend.send(Command::Typing {
            conversation_id: target.id,
            thread_root_id,
        });
    }

    /// The typing line under the messages; empty keeps its height so nothing jumps.
    pub fn set_typing(&self, text: Option<&str>) {
        self.typing_label.set_label(text.unwrap_or(" "));
    }

    fn record(&self, message_id: &str) -> Option<(Target, store::MessageRecord)> {
        let target = self.target.borrow().clone()?;
        let record = self
            .context
            .backend
            .store
            .messages_by_id(&target.id, &[message_id.to_owned()])
            .ok()?
            .remove(message_id)?;
        Some((target, record))
    }

    /// The message actions of the rows: `msg.react((id, reaction))`, `msg.reply(id)`,
    /// `msg.forward(id)`, `msg.copy(id)`, `msg.edit(id)`, `msg.delete(id)`,
    /// `msg.undo-delete(id)`.
    fn install_actions(self: &Rc<Self>) {
        let group = gio::SimpleActionGroup::new();
        let add =
            |name: &str, kind: &glib::VariantTy, run: fn(&Rc<Conversation>, &glib::Variant)| {
                let action = gio::SimpleAction::new(name, Some(kind));
                let weak = Rc::downgrade(self);
                action.connect_activate(move |_, parameter| {
                    if let (Some(conversation), Some(parameter)) = (weak.upgrade(), parameter) {
                        run(&conversation, parameter);
                    }
                });
                group.add_action(&action);
            };
        let pair = glib::VariantTy::new("(ss)").expect("valid variant type");
        add("react", pair, |this, parameter| {
            if let Some((id, key)) = parameter.get::<(String, String)>() {
                this.react(&id, &key);
            }
        });
        add("remind", pair, |this, parameter| {
            if let Some((id, key)) = parameter.get::<(String, String)>() {
                this.remind(id, &key);
            }
        });
        let id = glib::VariantTy::STRING;
        add("remind-remove", id, |this, parameter| {
            if let Some(id) = parameter.get::<String>() {
                this.remove_reminder(id);
            }
        });
        add("reply", id, |this, parameter| {
            if let Some(id) = parameter.get::<String>() {
                this.reply(&id);
            }
        });
        add("thread", id, |this, parameter| {
            if let Some(id) = parameter.get::<String>() {
                this.show_thread(&id);
            }
        });
        add("forward", id, |this, parameter| {
            if let Some(id) = parameter.get::<String>() {
                this.forward(&[id]);
            }
        });
        add("select", id, |this, parameter| {
            if let Some(id) = parameter.get::<String>() {
                this.select(&id);
            }
        });
        add("copy", id, |this, parameter| {
            // A forward's original text is copied too, as in Rusty Teams.
            if let Some((_, record)) = parameter.get::<String>().and_then(|id| this.record(&id)) {
                this.widget
                    .clipboard()
                    .set_text(&teams_core::copy_text(&record));
            }
        });
        add("save", id, |this, parameter| {
            if let Some(id) = parameter.get::<String>() {
                this.save(id, true);
            }
        });
        add("unsave", id, |this, parameter| {
            if let Some(id) = parameter.get::<String>() {
                this.save(id, false);
            }
        });
        add("pin", id, |this, parameter| {
            if let Some(id) = parameter.get::<String>() {
                this.pin(id, true);
            }
        });
        add("unpin", id, |this, parameter| {
            if let Some(id) = parameter.get::<String>() {
                this.pin(id, false);
            }
        });
        add("show-pinned", id, |this, parameter| {
            if let Some(id) = parameter.get::<String>() {
                this.show_pinned(&id);
            }
        });
        add("edit", id, |this, parameter| {
            if let Some((_, record)) = parameter.get::<String>().and_then(|id| this.record(&id))
                && let Some(body) = super::rich_text::body_of(&record)
            {
                this.composer.edit(record.message_id.clone(), &body);
            }
        });
        add("delete", id, |this, parameter| {
            this.delete(parameter.get::<String>(), false);
        });
        add("undo-delete", id, |this, parameter| {
            this.delete(parameter.get::<String>(), true);
        });
        self.widget.insert_action_group("msg", Some(&group));
    }

    /// A click on a reaction adds yours, or takes yours back when you already gave that emoji.
    /// What an "@" may name: the members and Everyone in a group chat; in a channel also the
    /// channel, its team and the team's tags; and people from the directory.
    fn mention_people(&self, query: String, reply: Box<dyn Fn(Vec<MentionChoice>)>) {
        let Some(target) = self.target.borrow().clone() else {
            return;
        };
        let context = self.context.clone();
        glib::spawn_future_local(async move {
            let found = context.backend.mention_candidates(&target.id, &query).await;
            reply(found.iter().map(MentionChoice::of).collect());
        });
    }

    /// A short note in the window that shows this view (the main one or a call's).
    pub fn toast(&self, text: &str) {
        let overlay = self
            .widget
            .ancestor(adw::ToastOverlay::static_type())
            .and_downcast::<adw::ToastOverlay>();
        if let Some(overlay) = overlay {
            overlay.add_toast(adw::Toast::builder().title(text).use_markup(false).build());
        }
    }

    fn react(&self, message_id: &str, key: &str) {
        let Some((target, record)) = self.record(message_id) else {
            return;
        };
        if key.is_empty() {
            // An emoji Teams has no reaction for (a flag, a new emoji).
            self.toast(&gettext("Teams has no reaction for that emoji"));
            return;
        }
        let me = self.context.me();
        let emoji = rows::reaction_emoji(key);
        let yours = teams_core::reactions(&record).into_iter().find(|info| {
            me.is_some() && info.user_id == me && rows::reaction_emoji(&info.reaction_type) == emoji
        });
        let (reaction, on) = match yours {
            Some(info) => (info.reaction_type, false),
            None => (key.to_owned(), true),
        };
        self.context.backend.send(Command::React {
            conversation_id: target.id,
            message_id: message_id.to_owned(),
            reaction,
            on,
        });
    }

    /// Reply: the next message quotes this one, with those chosen before; in a channel it goes into
    /// the thread.
    fn reply(&self, message_id: &str) {
        let Some((target, record)) = self.record(message_id) else {
            return;
        };
        // Beside a channel its thread has a box of its own.
        if target.channel && self.threads.get() {
            self.show_thread(message_id);
            return;
        }
        let author = record
            .sender_name
            .clone()
            .unwrap_or_else(|| gettext("Unknown"));
        // A forward without a comment quotes its original (Rusty Teams #245).
        let mut preview = teams_core::readable_text(&record);
        if preview.is_empty() {
            preview = teams_core::forwarded_texts(&record).join("\n");
        }
        let root = target.channel.then(|| {
            let id = record.reply_to_id.clone();
            let id = id.unwrap_or_else(|| record.message_id.clone());
            let post = self.record(&id).and_then(|(_, post)| post.sender_name);
            (id, post.unwrap_or_else(|| author.clone()))
        });
        let quote = Quote {
            id: record.message_id,
            author,
            preview,
        };
        if !self.composer.quote(root, quote) {
            self.toast(&tr!(
                "Up to {count} quoted replies can be added at a time.",
                count = MAX_QUOTES,
            ));
        }
    }

    /// Forward: the dialog for these messages; once they went, a toast with Open, as Rusty Teams'
    /// "Forwarded to" notice, and the checking ends.
    fn forward(self: &Rc<Self>, message_ids: &[String]) {
        let Some(target) = self.target.borrow().clone() else {
            return;
        };
        let records = self
            .context
            .backend
            .store
            .messages_by_id(&target.id, message_ids)
            // In the conversation's order, which messages sent at the same time keep.
            .map(|mut found| {
                message_ids
                    .iter()
                    .filter_map(|id| found.remove(id))
                    .collect()
            })
            .unwrap_or_default();
        let Some(source) =
            super::forward::source(&target.id, records, chrono::Local::now(), Clock::current())
        else {
            return;
        };
        let weak = Rc::downgrade(self);
        let sent = move |place: &Target| {
            let Some(this) = weak.upgrade() else {
                return;
            };
            this.cancel_selection();
            let overlay = this
                .widget
                .ancestor(adw::ToastOverlay::static_type())
                .and_downcast::<adw::ToastOverlay>();
            if let Some(overlay) = overlay {
                overlay.add_toast(
                    adw::Toast::builder()
                        .title(super::forward::sent_to(&place.title))
                        .use_markup(false)
                        .button_label(gettext("Open"))
                        .action_name("app.open-conversation")
                        .action_target(&place.id.to_variant())
                        .build(),
                );
            }
        };
        // The dialog was closed before the answer: the refusal shows here.
        let weak = Rc::downgrade(self);
        let failed = move |text: &str| {
            if let Some(this) = weak.upgrade() {
                this.toast(text);
            }
        };
        let dialog = super::forward::show(&self.widget, &self.context, source, sent, failed);
        // The menu that opened it is gone: back to the message box, or to Next while checking.
        let weak = Rc::downgrade(self);
        dialog.connect_closed(move |_| {
            if let Some(this) = weak.upgrade() {
                if this.selection.borrow().is_some() {
                    this.select_next.grab_focus();
                } else {
                    this.composer.focus();
                }
            }
        });
    }

    /// Forward › Multiple messages, in a chat: a check before each message, this one checked,
    /// and the count with Cancel and Next in place of the box.
    fn select(&self, message_id: &str) {
        let chat = self
            .target
            .borrow()
            .as_ref()
            .is_some_and(|target| !target.channel);
        if !chat || !self.context.backend.capabilities().forward {
            return;
        }
        let selection = forward::Selection::starting_with(message_id);
        self.selected_images
            .set(selection.image_count(&self.rows.borrow()));
        *self.selection.borrow_mut() = Some(selection);
        self.composer.widget.set_visible(false);
        self.select_bar.set_visible(true);
        self.rebind_rows();
        self.update_selection();
        self.select_next.grab_focus();
    }

    fn toggle_selected(&self, message_id: &str, check: &gtk::CheckButton) {
        let refused = {
            let mut selection = self.selection.borrow_mut();
            let Some(selection) = selection.as_mut() else {
                return;
            };
            if check.is_active() == selection.contains(message_id) {
                return;
            }
            !selection.toggle(message_id)
        };
        if refused {
            check.set_active(false);
            return;
        }
        if let Some(selection) = self.selection.borrow().as_ref() {
            self.selected_images
                .set(selection.image_count(&self.rows.borrow()));
        }
        self.update_selection();
    }

    /// The count, Next once one is checked, and which messages can be checked next and why not.
    fn update_selection(&self) {
        let selection = self.selection.borrow();
        let Some(selection) = selection.as_ref() else {
            return;
        };
        self.select_count
            .set_label(&forward::selected(selection.len()));
        self.select_next.set_sensitive(selection.len() > 0);
        let rows = self.rows.borrow();
        let items: HashMap<&str, &MessageItem> = rows
            .iter()
            .filter_map(|row| match row {
                Row::Message(item) => Some((item.id.as_str(), item)),
                _ => None,
            })
            .collect();
        let images = self.selected_images.get();
        self.checks.borrow_mut().retain(|id, check| {
            let Some(check) = check.upgrade() else {
                return false;
            };
            let item = items.get(id.as_str()).copied();
            show_reason(
                &check,
                forward::block_reason(item, selection, images).as_deref(),
            );
            true
        });
    }

    /// Next: the dialog for the checked messages, oldest first. The checks stay until they went.
    fn forward_selected(self: &Rc<Self>) {
        let ids = self
            .selection
            .borrow()
            .as_ref()
            .map(|selection| selection.ordered_ids(&self.rows.borrow()))
            .unwrap_or_default();
        if !ids.is_empty() {
            self.forward(&ids);
        }
    }

    /// Ends the checking without redrawing the rows; whether it was on.
    fn end_selection(&self) -> bool {
        if self.selection.borrow_mut().take().is_none() {
            return false;
        }
        self.checks.borrow_mut().clear();
        self.select_bar.set_visible(false);
        self.composer.widget.set_visible(true);
        true
    }

    /// Cancel, Escape or the forward sent: the rows without checks and the box back.
    fn cancel_selection(&self) {
        if self.end_selection() {
            self.rebind_rows();
            self.composer.focus();
        }
    }

    /// Every row made again, with or without its check.
    fn rebind_rows(&self) {
        let count = self.model.n_items();
        self.model.items_changed(0, count, count);
    }

    fn delete(&self, message_id: Option<String>, undo: bool) {
        let Some((target, record)) = message_id.and_then(|id| self.record(&id)) else {
            return;
        };
        self.context.backend.send(Command::Delete {
            conversation_id: target.id,
            message_id: record.message_id,
            undo,
        });
    }

    /// Files dropped on the conversation are attached to the next message.
    fn accept_dropped_files(self: &Rc<Self>) {
        let drop = gtk::DropTarget::new(gdk::FileList::static_type(), gdk::DragAction::COPY);
        let weak = Rc::downgrade(self);
        drop.connect_drop(move |_, value, _, _| {
            let (Some(conversation), Ok(list)) = (weak.upgrade(), value.get::<gdk::FileList>())
            else {
                return false;
            };
            if conversation.target.borrow().is_none() {
                return false;
            }
            conversation
                .composer
                .add_files(list.files().iter().filter_map(|file| file.path()));
            true
        });
        self.widget.add_controller(drop);
    }

    /// Whether the newest message is in view (to decide about marking read).
    pub fn at_bottom(&self) -> bool {
        self.stick.get()
    }
}

/// Holds the message list and chooses where the keyboard focus enters it.
mod focus_entry {
    use std::cell::RefCell;

    use adw::subclass::prelude::*;
    use gtk::glib;
    use gtk::prelude::*;

    type Enter = Box<dyn Fn(gtk::DirectionType) -> bool>;

    #[derive(Default)]
    pub struct FocusEntry {
        pub enter: RefCell<Option<Enter>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for FocusEntry {
        const NAME: &'static str = "ConfluxFocusEntry";
        type Type = super::FocusEntry;
        type ParentType = adw::Bin;
    }

    impl ObjectImpl for FocusEntry {}

    impl WidgetImpl for FocusEntry {
        fn focus(&self, direction: gtk::DirectionType) -> bool {
            // Within the list, and out of it, the list decides. By the window's focus: when a row
            // with the focus is made again, the focus child stays set though the focus is gone.
            let obj = self.obj();
            let focus = obj.root().and_then(|root| root.focus());
            if focus.is_some_and(|focus| focus.is_ancestor(&*obj)) {
                return self.parent_focus(direction);
            }
            self.enter
                .borrow()
                .as_ref()
                .is_some_and(|enter| enter(direction))
        }
    }

    impl BinImpl for FocusEntry {}
}

glib::wrapper! {
    pub struct FocusEntry(ObjectSubclass<focus_entry::FocusEntry>)
        @extends adw::Bin, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl FocusEntry {
    fn new(child: &gtk::ListBox) -> Self {
        glib::Object::builder().property("child", child).build()
    }

    fn set_enter(&self, enter: impl Fn(gtk::DirectionType) -> bool + 'static) {
        use gtk::subclass::prelude::ObjectSubclassIsExt;
        *self.imp().enter.borrow_mut() = Some(Box::new(enter));
    }
}

/// A check that cannot be checked says why, as Rusty Teams' tooltip, and to screen readers.
fn show_reason(check: &gtk::CheckButton, reason: Option<&str>) {
    check.set_sensitive(reason.is_none());
    check.set_tooltip_text(reason);
    match reason {
        Some(reason) => check.update_property(&[gtk::accessible::Property::Description(reason)]),
        None => check.reset_property(gtk::AccessibleProperty::Description),
    }
}
