//! The open chat or channel: message list and composer.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};

use super::composer::Composer;
use super::rows::{self, Row};
use super::{Ctx, Target, splice_diff};
use crate::backend::Command;

const PAGE: usize = 60;
const STICK_SLACK: f64 = 48.0;
/// A position anchor that no relayout used within this time is dropped.
const ANCHOR_WINDOW: std::time::Duration = std::time::Duration::from_millis(400);

pub struct Conversation {
    pub widget: gtk::Box,
    context: Ctx,
    model: gio::ListStore,
    rows: RefCell<Vec<Row>>,
    scroller: gtk::ScrolledWindow,
    /// Keep the newest message in view while the list grows.
    stick: Cell<bool>,
    /// Distance from the bottom to restore after older messages were added above.
    anchor: Rc<Cell<Option<f64>>>,
    target: RefCell<Option<Target>>,
    limit: Cell<usize>,
    pub composer: Rc<Composer>,
    drafts: RefCell<HashMap<String, String>>,
}

impl Conversation {
    pub fn new(context: Ctx) -> Rc<Conversation> {
        let model = gio::ListStore::new::<glib::BoxedAnyObject>();
        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["messages"])
            .build();
        let clamp = adw::Clamp::builder()
            .maximum_size(960)
            .tightening_threshold(600)
            .child(&list)
            .build();
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&clamp)
            .build();
        let composer = Composer::new();
        let widget = gtk::Box::new(gtk::Orientation::Vertical, 0);
        widget.append(&scroller);
        widget.append(&composer.widget);

        let conversation = Rc::new(Conversation {
            widget,
            context,
            model,
            rows: RefCell::default(),
            scroller,
            stick: Cell::new(true),
            anchor: Rc::new(Cell::new(None)),
            target: RefCell::default(),
            limit: Cell::new(PAGE),
            composer,
            drafts: RefCell::default(),
        });

        let weak = Rc::downgrade(&conversation);
        list.bind_model(Some(&conversation.model), move |object| {
            let Some(conversation) = weak.upgrade() else {
                return gtk::Label::new(None).upcast();
            };
            conversation.row_widget(object)
        });

        let adjustment = conversation.scroller.vadjustment();
        let weak = Rc::downgrade(&conversation);
        adjustment.connect_value_changed(move |adjustment| {
            if let Some(conversation) = weak.upgrade() {
                let bottom = adjustment.upper() - adjustment.page_size();
                conversation
                    .stick
                    .set(adjustment.value() >= bottom - STICK_SLACK);
            }
        });
        let weak = Rc::downgrade(&conversation);
        adjustment.connect_upper_notify(move |adjustment| {
            if let Some(conversation) = weak.upgrade() {
                conversation.settle(adjustment);
            }
        });
        let weak = Rc::downgrade(&conversation);
        conversation.scroller.connect_edge_reached(move |_, edge| {
            if edge == gtk::PositionType::Top
                && let Some(conversation) = weak.upgrade()
            {
                conversation.load_older();
            }
        });

        let weak = Rc::downgrade(&conversation);
        conversation
            .composer
            .connect_send(move |markdown, reply_to| {
                let Some(conversation) = weak.upgrade() else {
                    return;
                };
                let Some(target) = conversation.target.borrow().clone() else {
                    return;
                };
                conversation.drafts.borrow_mut().remove(&target.id);
                conversation.stick.set(true);
                let command = match (target.channel, reply_to) {
                    (true, None) => Command::Post {
                        channel_id: target.id,
                        markdown,
                    },
                    (_, thread_root_id) => Command::Send {
                        conversation_id: target.id,
                        markdown,
                        thread_root_id,
                    },
                };
                conversation.context.backend.send(command);
            });
        conversation
    }

    fn row_widget(self: &Rc<Self>, object: &glib::Object) -> gtk::Widget {
        let Some(boxed) = object.downcast_ref::<glib::BoxedAnyObject>() else {
            return gtk::Label::new(None).upcast();
        };
        let row = boxed.borrow::<Row>();
        let child = match &*row {
            Row::Day(label) => rows::day_widget(label),
            Row::Event(text) => rows::event_widget(text),
            Row::Message(item) => rows::message_widget(&self.context, item),
            Row::Post { root, replies } => {
                let weak = Rc::downgrade(self);
                rows::post_widget(&self.context, root, replies, move |id, author| {
                    if let Some(conversation) = weak.upgrade() {
                        conversation.composer.set_reply(Some((id, author)));
                    }
                })
            }
        };
        let row = gtk::ListBoxRow::builder()
            .activatable(false)
            .selectable(false)
            .focusable(false)
            .child(&child)
            .build();
        row.upcast()
    }

    /// After the list grew: stay at the bottom, or keep the reading position when older messages
    /// came in above.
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
        glib::idle_add_local_once(move || {
            let from_bottom = from_bottom.unwrap_or_else(|| adjustment.page_size());
            adjustment.set_value(adjustment.upper() - from_bottom);
        });
    }

    pub fn target(&self) -> Option<Target> {
        self.target.borrow().clone()
    }

    pub fn open(&self, target: Target) {
        if let Some(previous) = self.target.borrow().as_ref() {
            let text = self.composer.text();
            let mut drafts = self.drafts.borrow_mut();
            if text.trim().is_empty() {
                drafts.remove(&previous.id);
            } else {
                drafts.insert(previous.id.clone(), text);
            }
        }
        self.composer.set_reply(None);
        self.composer.set_text(
            self.drafts
                .borrow()
                .get(&target.id)
                .map_or("", String::as_str),
        );
        self.composer.set_placeholder(if target.channel {
            "Start a post"
        } else {
            "Type a message"
        });
        self.limit.set(PAGE);
        self.stick.set(true);
        self.anchor.set(None);
        // A different conversation replaces every row.
        self.model.remove_all();
        self.rows.borrow_mut().clear();
        *self.target.borrow_mut() = Some(target.clone());
        self.reload();
        self.context.backend.send(Command::Open(target.id));
        // After the click that opened the chat has finished, or focus stays on the list row.
        let composer = Rc::downgrade(&self.composer);
        glib::idle_add_local_once(move || {
            if let Some(composer) = composer.upgrade() {
                composer.focus();
            }
        });
    }

    /// Reads the open conversation from the cache again and updates the rows that changed.
    pub fn reload(&self) {
        let Some(target) = self.target.borrow().clone() else {
            return;
        };
        let records = match self
            .context
            .backend
            .store
            .messages(&target.id, None, self.limit.get())
        {
            Ok(records) => records,
            Err(error) => {
                log::warn!("messages not read from the cache: {error}");
                return;
            }
        };
        let me = self.context.me();
        let rows = if target.channel {
            rows::channel_rows(&records, me.as_deref(), rows::today())
        } else {
            rows::chat_rows(&records, me.as_deref(), rows::today())
        };
        let adjustment = self.scroller.vadjustment();
        let from_bottom = adjustment.upper() - adjustment.value();
        let (prefix, suffix) = splice_diff(&self.model, &mut self.rows.borrow_mut(), rows);
        // Rows added above the reading position (older messages): keep what the user reads in
        // place. Changes further down leave the top where it is anyway.
        if !self.stick.get() && suffix > 0 && prefix <= 1 {
            self.anchor.set(Some(from_bottom));
            let anchor = self.anchor.clone();
            glib::timeout_add_local_once(ANCHOR_WINDOW, move || anchor.set(None));
        }
    }

    /// Builds the rows again for new pictures; skipped while the user reads further up, where
    /// a rebuild would move the text.
    pub fn redraw(&self) {
        if !self.stick.get() {
            return;
        }
        self.model.remove_all();
        self.rows.borrow_mut().clear();
        self.reload();
    }

    /// A message that could not be sent goes back into the composer, unless the user is already
    /// writing something else there.
    pub fn restore_unsent(&self, conversation_id: &str, markdown: &str) {
        let open = self
            .target
            .borrow()
            .as_ref()
            .is_some_and(|target| target.id == conversation_id);
        if open && self.composer.text().trim().is_empty() {
            self.composer.set_text(markdown);
        } else if !open {
            self.drafts
                .borrow_mut()
                .entry(conversation_id.to_owned())
                .or_insert_with(|| markdown.to_owned());
        }
    }

    fn load_older(&self) {
        let Some(target) = self.target.borrow().clone() else {
            return;
        };
        let adjustment = self.scroller.vadjustment();
        if adjustment.upper() <= adjustment.page_size() {
            return;
        }
        if self.rows.borrow().is_empty() {
            return;
        }
        self.limit.set(self.limit.get() + PAGE);
        self.reload();
        self.context.backend.send(Command::LoadOlder(target.id));
    }

    /// Whether the newest message is in view (to decide about marking read).
    pub fn at_bottom(&self) -> bool {
        self.stick.get()
    }
}
