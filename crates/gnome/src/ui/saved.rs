//! The messages you saved, as Rusty Teams' Saved view.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use chrono::Local;
use gtk::glib;
use teams_core::SavedMessage;

use super::Ctx;
use crate::format::{self, Clock};
use crate::i18n::{gettext, tr};

type Open = Rc<dyn Fn(&SavedMessage)>;
type Place = Rc<dyn Fn(&SavedMessage) -> Option<String>>;

struct List {
    context: Ctx,
    dialog: adw::Dialog,
    view: adw::ToolbarView,
    toasts: adw::ToastOverlay,
    open: Open,
    place: Place,
    /// What is drawn; none while it is read for the first time.
    drawn: RefCell<Option<Vec<SavedMessage>>>,
}

/// `open` shows a message; `place` names its chat or channel.
pub fn show(
    context: &Ctx,
    parent: &impl IsA<gtk::Widget>,
    place: impl Fn(&SavedMessage) -> Option<String> + 'static,
    open: impl Fn(&SavedMessage) + 'static,
) {
    let view = adw::ToolbarView::new();
    view.add_top_bar(&adw::HeaderBar::new());
    let toasts = adw::ToastOverlay::new();
    toasts.set_child(Some(&view));
    let dialog = adw::Dialog::builder()
        .title(gettext("Saved Messages"))
        .content_width(480)
        .content_height(480)
        .child(&toasts)
        .build();
    let list = Rc::new(List {
        context: context.clone(),
        dialog: dialog.clone(),
        view,
        toasts,
        open: Rc::new(open),
        place: Rc::new(place),
        drawn: RefCell::default(),
    });
    list.draw(true);
    // The buttons hold it weakly: the dialog keeps it until it closes.
    let owner = RefCell::new(Some(list.clone()));
    dialog.connect_closed(move |_| {
        owner.borrow_mut().take();
    });
    dialog.present(Some(parent));
    glib::spawn_future_local(async move {
        if let Err(reason) = list.context.backend.sync_saved().await {
            log::warn!("saved messages not listed: {reason}");
            if list.context.backend.saved_messages().is_some() {
                list.toast(&not_read());
            }
        }
        list.draw(false);
    });
}

impl List {
    fn toast(&self, text: &str) {
        self.toasts.add_toast(adw::Toast::new(text));
    }

    /// `reading`: Teams' list is on its way.
    fn draw(self: &Rc<Self>, reading: bool) {
        let saved = self.context.backend.saved_messages();
        if saved.is_none() && reading {
            let spinner = adw::Spinner::builder()
                .width_request(32)
                .height_request(32)
                .halign(gtk::Align::Center)
                .valign(gtk::Align::Center)
                .build();
            self.view.set_content(Some(&spinner));
            return;
        }
        let Some(saved) = saved else {
            let failed = adw::StatusPage::builder()
                .icon_name("network-error-symbolic")
                .title(not_read())
                .build();
            self.view.set_content(Some(&failed));
            return;
        };
        // Drawn again only when it changed: it would scroll back to its start.
        if self.drawn.borrow().as_ref() == Some(&saved) {
            return;
        }
        self.drawn.replace(Some(saved.clone()));
        if saved.is_empty() {
            let empty = adw::StatusPage::builder()
                .icon_name("user-bookmarks-symbolic")
                .title(gettext("No Saved Messages"))
                .description(gettext("Use Save This Message in the menu of a message."))
                .build();
            self.view.set_content(Some(&empty));
            return;
        }
        let page = adw::PreferencesPage::new();
        let group = adw::PreferencesGroup::new();
        for message in &saved {
            group.add(&self.row(&group, message));
        }
        page.add(&group);
        self.view.set_content(Some(&page));
    }

    /// An unsaved message's row goes, and the keyboard is on the one that takes its place.
    fn take_out(
        self: &Rc<Self>,
        group: &adw::PreferencesGroup,
        row: &adw::ActionRow,
        message: &SavedMessage,
    ) {
        // The list was drawn again meanwhile, perhaps still with the message.
        if row.root().is_none() {
            self.drawn.take();
            self.draw(false);
            return;
        }
        if let Some(drawn) = self.drawn.borrow_mut().as_mut() {
            drawn.retain(|one| one != message);
        }
        let next = row.next_sibling().or_else(|| row.prev_sibling());
        let focused = row.focus_child().is_some() || row.has_focus();
        group.remove(row);
        if let Some(next) = next.filter(|_| focused) {
            next.grab_focus();
        }
        // The last one went, or the list changed meanwhile.
        self.draw(false);
    }

    fn row(
        self: &Rc<Self>,
        group: &adw::PreferencesGroup,
        message: &SavedMessage,
    ) -> adw::ActionRow {
        let name = message.author_name.clone();
        let time = format::list_time(message.saved_at, Local::now(), Clock::current());
        let row = adw::ActionRow::builder()
            .use_markup(false)
            .title(tr!(
                "{name}: {text}",
                name = name
                    .filter(|name| !name.trim().is_empty())
                    .unwrap_or_else(|| gettext("Unknown")),
                text = format::one_line(&message.preview)
            ))
            .title_lines(2)
            .subtitle(match (self.place)(message) {
                Some(place) => tr!("{place}, {time}", place = place, time = time),
                None => time,
            })
            .subtitle_lines(1)
            .activatable(true)
            .build();
        let (open, dialog, opened) = (self.open.clone(), self.dialog.downgrade(), message.clone());
        row.connect_activated(move |_| {
            if let Some(dialog) = dialog.upgrade() {
                dialog.close();
            }
            open(&opened);
        });
        let button = gtk::Button::builder()
            .icon_name("list-remove-symbolic")
            .tooltip_text(gettext("Unsave"))
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .build();
        let (list, message) = (Rc::downgrade(self), message.clone());
        let (group, line) = (group.downgrade(), row.downgrade());
        button.connect_clicked(move |button| {
            let (Some(list), Some(group), Some(row)) =
                (list.upgrade(), group.upgrade(), line.upgrade())
            else {
                return;
            };
            // Off, it would lose the keyboard focus to another row's button.
            row.grab_focus();
            button.set_sensitive(false);
            let (button, message) = (button.clone(), message.clone());
            glib::spawn_future_local(async move {
                match list.context.backend.set_saved(message.clone(), false).await {
                    Ok(()) => list.take_out(&group, &row, &message),
                    Err(reason) => {
                        log::warn!("message not unsaved: {reason}");
                        button.set_sensitive(true);
                        list.toast(&not_changed(false));
                    }
                }
            });
        });
        row.add_suffix(&button);
        row
    }
}

fn not_read() -> String {
    gettext("Could Not Update Saved Messages")
}

/// The notice when Teams did not take the change.
pub fn not_changed(saved: bool) -> String {
    if saved {
        gettext("Could not save the message")
    } else {
        gettext("Could not unsave the message")
    }
}
