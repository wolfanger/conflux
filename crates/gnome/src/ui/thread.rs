//! The thread beside a conversation, after Rusty Teams' `thread_pane.rs`: the message and its
//! replies, a box to answer in the thread, and Follow for a channel's.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;

use super::conversation::Conversation;
use super::{Ctx, Target};
use crate::backend::Command;
use crate::i18n::gettext;

/// Narrower than this, the thread covers the messages instead of squeezing them.
const BESIDE_WIDTH: f64 = 700.0;
const MIN_WIDTH: f64 = 300.0;
const MAX_WIDTH: f64 = 440.0;

pub struct ThreadPane {
    pub widget: adw::BreakpointBin,
    split: adw::OverlaySplitView,
    pub conversation: Rc<Conversation>,
    /// The conversation it stands beside.
    main: Rc<Conversation>,
    context: Ctx,
    title: adw::WindowTitle,
    follow: gtk::Button,
    /// "Send to": only the thread, or the chat as well. A channel has no choice.
    send_to: gtk::DropDown,
    following: Cell<bool>,
    /// The thread it shows, by conversation and root.
    shown: RefCell<Option<(String, String)>>,
}

impl ThreadPane {
    pub fn new(context: Ctx, main: Rc<Conversation>) -> Rc<ThreadPane> {
        let conversation = Conversation::thread_pane(context.clone());
        let title = adw::WindowTitle::new("", "");
        let close = gtk::Button::builder()
            .icon_name("window-close-symbolic")
            .tooltip_text(gettext("Close Thread"))
            .build();
        let follow = gtk::Button::new();
        let header = adw::HeaderBar::builder()
            .show_start_title_buttons(false)
            .show_end_title_buttons(false)
            .title_widget(&title)
            .build();
        header.pack_end(&close);
        header.pack_end(&follow);
        let send_to = gtk::DropDown::from_strings(&[
            &gettext("Send to: Thread Only"),
            &gettext("Send to: Thread and Chat"),
        ]);
        send_to.set_halign(gtk::Align::Start);
        send_to.set_margin_start(12);
        send_to.set_margin_bottom(6);
        send_to.add_css_class("flat");
        let body = gtk::Box::new(gtk::Orientation::Vertical, 0);
        body.append(&conversation.widget);
        body.append(&send_to);
        let page = adw::ToolbarView::new();
        page.add_top_bar(&header);
        page.set_content(Some(&body));
        let split = adw::OverlaySplitView::builder()
            .content(&main.widget)
            .sidebar(&page)
            .sidebar_position(gtk::PackType::End)
            .min_sidebar_width(MIN_WIDTH)
            .max_sidebar_width(MAX_WIDTH)
            .sidebar_width_fraction(0.42)
            .pin_sidebar(true)
            .show_sidebar(false)
            .enable_show_gesture(false)
            .build();
        let widget = adw::BreakpointBin::builder()
            .width_request(300)
            .height_request(150)
            .child(&split)
            .build();
        let narrow = adw::Breakpoint::new(adw::BreakpointCondition::new_length(
            adw::BreakpointConditionLengthType::MaxWidth,
            BESIDE_WIDTH,
            adw::LengthUnit::Sp,
        ));
        narrow.add_setter(&split, "collapsed", Some(&true.to_value()));
        widget.add_breakpoint(narrow);
        let this = Rc::new(ThreadPane {
            widget,
            split,
            conversation,
            main,
            context,
            title,
            follow,
            send_to,
            following: Cell::new(false),
            shown: RefCell::default(),
        });
        this.connect(&close, &page);
        this
    }

    fn connect(self: &Rc<Self>, close: &gtk::Button, page: &adw::ToolbarView) {
        let weak = Rc::downgrade(self);
        close.connect_clicked(move |_| {
            if let Some(this) = weak.upgrade() {
                this.close();
            }
        });
        // Also by a click beside it, where it covers the messages.
        let weak = Rc::downgrade(self);
        self.split.connect_show_sidebar_notify(move |split| {
            if let Some(this) = weak.upgrade()
                && !split.shows_sidebar()
            {
                this.shown.borrow_mut().take();
                this.main.composer.focus();
            }
        });
        // Escape in the box first drops a quote or ends an edit there.
        let keys = gtk::EventControllerKey::new();
        let weak = Rc::downgrade(self);
        keys.connect_key_pressed(move |_, key, _, _| match weak.upgrade() {
            Some(this) if key == gtk::gdk::Key::Escape => {
                this.close();
                glib::Propagation::Stop
            }
            _ => glib::Propagation::Proceed,
        });
        page.add_controller(keys);
        let weak = Rc::downgrade(self);
        self.follow.connect_clicked(move |_| {
            if let Some(this) = weak.upgrade() {
                this.toggle_follow();
            }
        });
        let weak = Rc::downgrade(self);
        self.send_to.connect_selected_notify(move |choice| {
            if let Some(this) = weak.upgrade() {
                this.conversation.set_share_in_main(choice.selected() == 1);
            }
        });
        let send_to = self.send_to.downgrade();
        self.conversation.connect_share(move |share| {
            if let Some(send_to) = send_to.upgrade() {
                send_to.set_selected(u32::from(share));
            }
        });
        let weak = Rc::downgrade(self);
        self.main
            .connect_open_thread(move |target, root, message_id| {
                if let Some(this) = weak.upgrade() {
                    this.open(target, root, message_id);
                }
            });
    }

    fn open(&self, target: &Target, root: &str, message_id: Option<&str>) {
        let shown = Some((target.id.clone(), root.to_owned()));
        if *self.shown.borrow() != shown {
            self.shown.replace(shown);
            // Where a reply goes is chosen for one thread, not for the next.
            self.send_to.set_selected(0);
            self.conversation.open(Target {
                thread_root: Some(root.to_owned()),
                ..target.clone()
            });
        }
        self.send_to.set_visible(!target.channel);
        self.follow.set_visible(target.channel);
        self.split.set_show_sidebar(true);
        self.refresh();
        match message_id {
            Some(id) => {
                self.conversation.reveal(id);
            }
            None => self.conversation.composer.focus(),
        }
    }

    pub fn close(&self) {
        self.split.set_show_sidebar(false);
    }

    /// The conversation is gone, and its threads with it.
    pub fn channel_gone(&self, conversation_id: &str) {
        self.close();
        let target = self.conversation.target();
        if target.is_some_and(|target| target.id == conversation_id) {
            self.conversation.leave();
        }
        self.conversation.forget_drafts(conversation_id);
    }

    /// Another conversation opened: its threads are its own.
    pub fn leave(&self, conversation_id: &str) {
        let other = self
            .shown
            .borrow()
            .as_ref()
            .is_some_and(|(id, _)| id != conversation_id);
        if other {
            self.close();
        }
    }

    fn shows(&self, conversation_id: &str) -> bool {
        let shown = self.shown.borrow();
        shown.as_ref().is_some_and(|(id, _)| id == conversation_id)
    }

    /// Messages of this conversation changed.
    pub fn messages_changed(&self, conversation_id: &str) {
        if self.shows(conversation_id) {
            self.conversation.reload();
            self.refresh();
        }
    }

    /// The title, Follow, and what was seen.
    fn refresh(&self) {
        let Some((id, root)) = self.shown.borrow().clone() else {
            return;
        };
        let store = &self.context.backend.store;
        let messages = store.thread_messages(&id, &root).unwrap_or_default();
        let first = messages.iter().find(|message| message.message_id == root);
        // Teams names a thread by the start of its first message.
        let title = match first {
            Some(_) if messages.len() == 1 => gettext("New Thread"),
            Some(first) => {
                let subject = first.subject.clone().filter(|text| !text.trim().is_empty());
                let text = subject.unwrap_or_else(|| teams_core::readable_text(first));
                crate::format::one_line(&text)
            }
            None => gettext("Thread"),
        };
        self.title.set_title(&title);
        let state = store.thread_state(&id, &root).ok().flatten();
        let state = state
            .and_then(|state| u64::try_from(state.follow?).ok())
            .and_then(teams_core::PostFollowState::from_code);
        // Who wrote in a thread follows it, until they say otherwise.
        let me = self.context.me();
        let wrote = messages
            .iter()
            .any(|message| message.sender_id.is_some() && message.sender_id == me);
        let following = state.map_or(wrote, |state| state.followed());
        self.following.set(following);
        // The bell says how it is, its name what a click does.
        let (icon, name) = if following {
            (
                "preferences-system-notifications-symbolic",
                gettext("Unfollow Thread"),
            )
        } else {
            ("notifications-disabled-symbolic", gettext("Follow Thread"))
        };
        self.follow.set_icon_name(icon);
        self.follow.set_tooltip_text(Some(&name));
        self.follow
            .update_property(&[gtk::accessible::Property::Label(&name)]);
        self.main.thread_seen(&id, &root);
    }

    fn toggle_follow(self: &Rc<Self>) {
        let Some((channel_id, root_id)) = self.shown.borrow().clone() else {
            return;
        };
        let follow = !self.following.get();
        let (done, answer) = async_channel::bounded(1);
        self.follow.set_sensitive(false);
        self.context.backend.send(Command::FollowThread {
            channel_id,
            root_id,
            follow,
            done,
        });
        let this = self.clone();
        glib::spawn_future_local(async move {
            let answer = answer.recv().await;
            this.follow.set_sensitive(true);
            this.refresh();
            let text = match (answer, follow) {
                (Ok(Ok(())), true) => gettext("Thread followed"),
                (Ok(Ok(())), false) => gettext("Thread unfollowed"),
                (failed, _) => {
                    log::warn!("thread not followed or unfollowed: {failed:?}");
                    if follow {
                        gettext("Couldn't follow the thread")
                    } else {
                        gettext("Couldn't unfollow the thread")
                    }
                }
            };
            this.main.toast(&text);
        });
    }
}
