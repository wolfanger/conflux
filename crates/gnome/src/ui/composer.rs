//! Message box at the bottom of a conversation. Enter sends, Shift+Enter starts a new line.
//! Text is sent as Markdown, which the backend turns into the Teams HTML body.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gdk, glib};

type SendHandler = Box<dyn Fn(String, Option<String>)>;

pub struct Composer {
    pub widget: gtk::Box,
    view: gtk::TextView,
    placeholder: gtk::Label,
    reply_bar: gtk::Revealer,
    reply_label: gtk::Label,
    send_button: gtk::Button,
    reply_to: RefCell<Option<String>>,
    on_send: RefCell<Option<SendHandler>>,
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
        view.update_property(&[gtk::accessible::Property::Label("Message")]);
        let placeholder = gtk::Label::builder()
            .label("Type a message")
            .xalign(0.0)
            .valign(gtk::Align::Start)
            .margin_top(9)
            .margin_start(14)
            .can_target(false)
            .css_classes(["dim-label"])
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
        let send_button = gtk::Button::builder()
            .icon_name(format!("{}-send-symbolic", crate::APP_ID))
            .tooltip_text("Send")
            .valign(gtk::Align::End)
            .sensitive(false)
            .css_classes(["circular", "suggested-action"])
            .build();
        let input = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        input.append(&field);
        input.append(&send_button);

        let reply_label = gtk::Label::builder()
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .css_classes(["caption"])
            .build();
        let cancel = gtk::Button::builder()
            .icon_name("window-close-symbolic")
            .tooltip_text("Cancel reply")
            .css_classes(["flat", "circular"])
            .build();
        let reply_row = gtk::Box::builder()
            .spacing(6)
            .margin_bottom(4)
            .margin_start(4)
            .build();
        reply_row.append(&reply_label);
        reply_row.append(&cancel);
        let reply_bar = gtk::Revealer::builder()
            .child(&reply_row)
            .transition_type(gtk::RevealerTransitionType::SlideUp)
            .build();

        let widget = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .margin_top(6)
            .margin_bottom(12)
            .margin_start(12)
            .margin_end(12)
            .build();
        widget.append(&reply_bar);
        widget.append(&input);
        let clamp = adw::Clamp::builder()
            .maximum_size(960)
            .child(&widget)
            .build();
        let outer = gtk::Box::new(gtk::Orientation::Vertical, 0);
        outer.append(&clamp);

        let composer = Rc::new(Composer {
            widget: outer,
            view,
            placeholder,
            reply_bar,
            reply_label,
            send_button,
            reply_to: RefCell::default(),
            on_send: RefCell::default(),
        });

        let weak = Rc::downgrade(&composer);
        composer.view.buffer().connect_changed(move |buffer| {
            if let Some(composer) = weak.upgrade() {
                let empty = buffer.char_count() == 0;
                composer.placeholder.set_visible(empty);
                let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), false);
                composer.send_button.set_sensitive(!text.trim().is_empty());
            }
        });
        let weak = Rc::downgrade(&composer);
        composer.send_button.connect_clicked(move |_| {
            if let Some(composer) = weak.upgrade() {
                composer.submit();
            }
        });
        let weak = Rc::downgrade(&composer);
        cancel.connect_clicked(move |_| {
            if let Some(composer) = weak.upgrade() {
                composer.set_reply(None);
            }
        });
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(&composer);
        keys.connect_key_pressed(move |_, key, _, state| {
            let enter = matches!(key, gdk::Key::Return | gdk::Key::KP_Enter);
            let newline = state.intersects(
                gdk::ModifierType::SHIFT_MASK
                    | gdk::ModifierType::CONTROL_MASK
                    | gdk::ModifierType::ALT_MASK,
            );
            if enter && !newline {
                if let Some(composer) = weak.upgrade() {
                    composer.submit();
                }
                return glib::Propagation::Stop;
            }
            if key == gdk::Key::Escape
                && let Some(composer) = weak.upgrade()
                && composer.reply_to.borrow().is_some()
            {
                composer.set_reply(None);
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        composer.view.add_controller(keys);
        composer
    }

    pub fn connect_send(&self, handler: impl Fn(String, Option<String>) + 'static) {
        *self.on_send.borrow_mut() = Some(Box::new(handler));
    }

    fn submit(&self) {
        let text = self.text();
        if text.trim().is_empty() {
            return;
        }
        let reply_to = self.reply_to.borrow().clone();
        if let Some(handler) = self.on_send.borrow().as_ref() {
            handler(text.trim_end().to_owned(), reply_to);
        }
        self.set_text("");
        self.set_reply(None);
    }

    pub fn text(&self) -> String {
        let buffer = self.view.buffer();
        buffer
            .text(&buffer.start_iter(), &buffer.end_iter(), false)
            .to_string()
    }

    pub fn set_text(&self, text: &str) {
        self.view.buffer().set_text(text);
    }

    pub fn set_placeholder(&self, text: &str) {
        self.placeholder.set_label(text);
        self.view
            .update_property(&[gtk::accessible::Property::Label(text)]);
    }

    /// `Some((post id, author))` turns the next send into a reply to that channel post.
    pub fn set_reply(&self, reply: Option<(String, String)>) {
        match reply {
            Some((id, author)) => {
                self.reply_label.set_label(&format!("Replying to {author}"));
                *self.reply_to.borrow_mut() = Some(id);
                self.reply_bar.set_reveal_child(true);
                self.focus();
            }
            None => {
                *self.reply_to.borrow_mut() = None;
                self.reply_bar.set_reveal_child(false);
            }
        }
    }

    pub fn focus(&self) {
        self.view.grab_focus();
    }
}
