//! What is pinned in the open conversation, above its messages: one at a time, as Rusty Teams'
//! pin banner. Its buttons use the conversation's `msg` actions.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gtk::{glib, pango};

use crate::i18n::{gettext, tr};

/// How long Unpin stays off once another message took the place of the one shown: a second press
/// meant for that one would unpin it for everyone.
const HOLD: std::time::Duration = std::time::Duration::from_secs(1);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pinned {
    pub message_id: String,
    /// None when the message could not be read.
    pub author: Option<String>,
    pub text: String,
}

pub struct PinBar {
    pub widget: adw::Clamp,
    author: gtk::Label,
    text: gtk::Label,
    open: gtk::Button,
    position: gtk::Label,
    steps: [gtk::Button; 2],
    unpin: gtk::Button,
    pins: RefCell<Vec<Pinned>>,
    shown: Cell<usize>,
    /// A pin is being changed.
    busy: Cell<bool>,
    /// Counts the times another message took the place, for the end of the last [`HOLD`].
    holds: Cell<u64>,
    held: Cell<bool>,
}

/// The pin `step` further on, going round.
fn stepped(index: usize, count: usize, step: isize) -> usize {
    if count == 0 {
        return 0;
    }
    (index as isize + step).rem_euclid(count as isize) as usize
}

/// Where the message shown before is now; the newest when it is gone.
fn place(pins: &[Pinned], shown: Option<&str>) -> usize {
    pins.iter()
        .position(|pin| Some(pin.message_id.as_str()) == shown)
        .unwrap_or_default()
}

impl PinBar {
    pub fn new() -> Rc<PinBar> {
        let author = gtk::Label::builder()
            .css_classes(["caption-heading"])
            .ellipsize(pango::EllipsizeMode::End)
            .build();
        let text = gtk::Label::builder()
            .css_classes(["caption"])
            .ellipsize(pango::EllipsizeMode::End)
            .single_line_mode(true)
            .hexpand(true)
            .xalign(0.0)
            .build();
        let message = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        message.append(&gtk::Image::from_icon_name("view-pin-symbolic"));
        message.append(&author);
        message.append(&text);
        // GTK warns about an action without its message, also while the bar is hidden.
        let nothing = "".to_variant();
        let open = gtk::Button::builder()
            .child(&message)
            .hexpand(true)
            .action_target(&nothing)
            .action_name("msg.show-pinned")
            .tooltip_text(gettext("Show Message"))
            .css_classes(["flat"])
            .build();
        let position = gtk::Label::builder()
            .css_classes(["caption", "dimmed", "numeric"])
            .build();
        let step = |icon: &str, tip: String| {
            gtk::Button::builder()
                .icon_name(icon)
                .tooltip_text(tip)
                .valign(gtk::Align::Center)
                .css_classes(["flat", "circular"])
                .build()
        };
        let steps = [
            step("go-previous-symbolic", gettext("Previous Pinned Message")),
            step("go-next-symbolic", gettext("Next Pinned Message")),
        ];
        let unpin = gtk::Button::builder()
            .label(gettext("Unpin"))
            .tooltip_text(gettext("Unpin for Everyone"))
            .valign(gtk::Align::Center)
            .css_classes(["flat", "caption-heading"])
            .build();
        let line = gtk::Box::builder()
            .spacing(4)
            .css_classes(["card", "pin-bar"])
            .margin_start(12)
            .margin_end(12)
            .margin_top(6)
            .margin_bottom(6)
            .build();
        line.append(&open);
        line.append(&position);
        line.append(&steps[0]);
        line.append(&steps[1]);
        line.append(&unpin);
        let widget = adw::Clamp::builder()
            .maximum_size(960)
            .tightening_threshold(600)
            .child(&line)
            .visible(false)
            .build();
        let bar = Rc::new(PinBar {
            widget,
            author,
            text,
            open,
            position,
            steps,
            unpin,
            pins: RefCell::default(),
            shown: Cell::default(),
            busy: Cell::default(),
            holds: Cell::default(),
            held: Cell::default(),
        });
        let weak = Rc::downgrade(&bar);
        bar.unpin.connect_clicked(move |button| {
            let Some(bar) = weak.upgrade() else {
                return;
            };
            let shown = bar.pins.borrow().get(bar.shown.get()).cloned();
            // Off while it works, the button would give the focus to any other.
            bar.open.grab_focus();
            if let Some(pin) = shown {
                let id = pin.message_id.to_variant();
                let _ = button.activate_action("msg.unpin", Some(&id));
            }
        });
        for (button, step) in bar.steps.iter().zip([-1, 1]) {
            let weak = Rc::downgrade(&bar);
            button.connect_clicked(move |_| {
                if let Some(bar) = weak.upgrade() {
                    let count = bar.pins.borrow().len();
                    bar.shown.set(stepped(bar.shown.get(), count, step));
                    bar.draw();
                }
            });
        }
        bar
    }

    /// Nothing pinned: no bar.
    pub fn show(self: &Rc<Self>, pins: Vec<Pinned>) {
        if *self.pins.borrow() == pins {
            return;
        }
        let before = self.pins.borrow().get(self.shown.get()).cloned();
        let before = before.map(|pin| pin.message_id);
        let shown = place(&pins, before.as_deref());
        let now = pins.get(shown).map(|pin| pin.message_id.clone());
        self.shown.set(shown);
        self.pins.replace(pins);
        self.draw();
        if now.is_some() && now != before {
            self.hold();
        }
    }

    pub fn set_busy(&self, busy: bool) {
        self.busy.set(busy);
        self.update_unpin();
    }

    fn update_unpin(&self) {
        self.unpin
            .set_sensitive(!self.busy.get() && !self.held.get());
    }

    fn hold(self: &Rc<Self>) {
        let hold = self.holds.get() + 1;
        self.holds.set(hold);
        self.held.set(true);
        self.update_unpin();
        let weak = Rc::downgrade(self);
        glib::timeout_add_local_once(HOLD, move || {
            if let Some(bar) = weak.upgrade()
                && bar.holds.get() == hold
            {
                bar.held.set(false);
                bar.update_unpin();
            }
        });
    }

    fn draw(&self) {
        let pins = self.pins.borrow();
        let pin = pins.get(self.shown.get());
        self.widget.set_visible(pin.is_some());
        let Some(pin) = pin else {
            return;
        };
        self.author.set_visible(pin.author.is_some());
        self.author
            .set_label(pin.author.as_deref().unwrap_or_default());
        self.text.set_label(&pin.text);
        let id = pin.message_id.to_variant();
        self.open.set_action_target_value(Some(&id));
        let spoken = match &pin.author {
            Some(author) => tr!(
                "Pinned message, {name}: {text}",
                name = author,
                text = pin.text
            ),
            None => pin.text.clone(),
        };
        self.open
            .update_property(&[gtk::accessible::Property::Label(&spoken)]);
        let several = pins.len() > 1;
        self.position.set_visible(several);
        self.position.set_label(&tr!(
            "{position} of {total}",
            position = self.shown.get() + 1,
            total = pins.len()
        ));
        for step in &self.steps {
            step.set_visible(several);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_go_round() {
        assert_eq!([stepped(0, 3, 1), stepped(2, 3, 1)], [1, 0]);
        assert_eq!([stepped(0, 3, -1), stepped(1, 3, -1)], [2, 0]);
        assert_eq!(stepped(0, 0, 1), 0);
    }

    #[test]
    fn a_new_pin_keeps_the_one_in_view() {
        let pins = ["3", "2", "1"].map(|id| Pinned {
            message_id: id.into(),
            author: None,
            text: String::new(),
        });
        assert_eq!(place(&pins, Some("2")), 1);
        assert_eq!(place(&pins, Some("gone")), 0);
        assert_eq!(place(&pins, None), 0);
    }
}
