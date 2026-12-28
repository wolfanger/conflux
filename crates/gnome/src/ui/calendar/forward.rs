//! Forward a meeting from its details, after Rusty Teams' `forward_meeting_dialog.rs` (#875):
//! people from your chats and the directory, found as New chat finds them, and an optional
//! note. Outlook sends the invitation; the organizer hears of it.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use adw::prelude::*;
use chatsvc::CalendarEvent;
use gtk::glib;

use super::CalendarUi;
use crate::calendar::{self, Invitee};
use crate::i18n::gettext;
use crate::ui::new_chat::{self, Pick};

struct Form {
    ui: Weak<CalendarUi>,
    dialog: adw::Dialog,
    entry: adw::EntryRow,
    suggestions: gtk::ListBox,
    picked_list: gtk::ListBox,
    note: adw::EntryRow,
    error: gtk::Label,
    forward: gtk::Button,
    event: CalendarEvent,
    series: bool,
    known: Vec<Pick>,
    picked: RefCell<Vec<Pick>>,
    shown: RefCell<Vec<Pick>>,
    /// Bumped on every keystroke, so a late directory answer is dropped.
    search: Cell<u64>,
}

pub fn show(ui: &Rc<CalendarUi>, parent: &adw::Dialog, event: &CalendarEvent, series: bool) {
    let dialog = adw::Dialog::builder()
        .title(if series {
            calendar::forward_series_title()
        } else {
            calendar::forward_title()
        })
        .content_width(420)
        .content_height(520)
        .build();
    let cancel = gtk::Button::with_label(&gettext("Cancel"));
    let forward = gtk::Button::builder()
        .label(gettext("Forward"))
        .css_classes(["suggested-action"])
        .build();
    let header = adw::HeaderBar::builder()
        .show_start_title_buttons(false)
        .show_end_title_buttons(false)
        .build();
    header.pack_start(&cancel);
    header.pack_end(&forward);
    let page = adw::PreferencesPage::new();
    let summary = adw::PreferencesGroup::new();
    summary.add(
        &gtk::Label::builder()
            .label(calendar::subject(event))
            .wrap(true)
            .xalign(0.0)
            .css_classes(["dimmed"])
            .build(),
    );
    page.add(&summary);
    let people = adw::PreferencesGroup::builder()
        .title(gettext("People"))
        .build();
    let entry = adw::EntryRow::builder()
        .title(gettext("Add People"))
        .build();
    let entries = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build();
    entries.append(&entry);
    people.add(&entries);
    let suggestions = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .margin_top(6)
        .visible(false)
        .build();
    suggestions.update_property(&[gtk::accessible::Property::Label(&gettext("Suggestions"))]);
    people.add(&suggestions);
    let picked_list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .margin_top(12)
        .visible(false)
        .build();
    picked_list.update_property(&[gtk::accessible::Property::Label(&gettext("Forward To"))]);
    people.add(&picked_list);
    page.add(&people);
    let notes = adw::PreferencesGroup::new();
    let note = adw::EntryRow::builder()
        .title(calendar::forward_note())
        .build();
    notes.add(&note);
    let error = gtk::Label::builder()
        .wrap(true)
        .xalign(0.0)
        .margin_top(12)
        .visible(false)
        .accessible_role(gtk::AccessibleRole::Alert)
        .css_classes(["error"])
        .build();
    notes.add(&error);
    page.add(&notes);
    let view = adw::ToolbarView::new();
    view.add_top_bar(&header);
    view.set_content(Some(&page));
    dialog.set_child(Some(&view));
    let form = Rc::new(Form {
        ui: Rc::downgrade(ui),
        dialog: dialog.clone(),
        entry: entry.clone(),
        suggestions,
        picked_list,
        note,
        error,
        forward: forward.clone(),
        event: event.clone(),
        series,
        known: new_chat::known_people(&ui.context),
        picked: RefCell::default(),
        shown: RefCell::default(),
        search: Cell::new(0),
    });
    let weak = Rc::downgrade(&form);
    entry.connect_changed(move |_| {
        if let Some(form) = weak.upgrade() {
            form.search();
        }
    });
    // Enter picks the first one found.
    let weak = Rc::downgrade(&form);
    entry.connect_entry_activated(move |_| {
        if let Some(form) = weak.upgrade() {
            let first = form.shown.borrow().first().cloned();
            if let Some(pick) = first {
                form.add(pick);
            }
        }
    });
    let weak = dialog.downgrade();
    cancel.connect_clicked(move |_| {
        if let Some(dialog) = weak.upgrade() {
            dialog.close();
        }
    });
    let weak = Rc::downgrade(&form);
    forward.connect_clicked(move |_| {
        if let Some(form) = weak.upgrade() {
            form.send();
        }
    });
    // The form lives as long as the dialog is open.
    let keep = RefCell::new(Some(form));
    dialog.connect_closed(move |_| drop(keep.take()));
    dialog.present(Some(parent));
    entry.grab_focus();
}

impl Form {
    fn search(self: &Rc<Self>) {
        let request = self.search.get() + 1;
        self.search.set(request);
        let query = self.entry.text().trim().to_owned();
        if query.is_empty() {
            self.show_found(Vec::new());
            return;
        }
        let local = new_chat::results(
            &self.known,
            Vec::new(),
            &query,
            &self.picked.borrow(),
            new_chat::RESULT_LIMIT,
        );
        self.show_found(local);
        let weak = Rc::downgrade(self);
        glib::timeout_add_local_once(new_chat::SEARCH_DEBOUNCE, move || {
            let Some(form) = weak.upgrade() else {
                return;
            };
            if form.search.get() != request {
                return;
            }
            let Some(ui) = form.ui.upgrade() else {
                return;
            };
            glib::spawn_future_local(async move {
                let found = ui.context.backend.search_people(&query).await;
                if form.search.get() != request {
                    return;
                }
                let merged = new_chat::results(
                    &form.known,
                    found,
                    &query,
                    &form.picked.borrow(),
                    new_chat::RESULT_LIMIT,
                );
                form.show_found(merged);
            });
        });
    }

    fn show_found(self: &Rc<Self>, list: Vec<Pick>) {
        self.suggestions.remove_all();
        let Some(ui) = self.ui.upgrade() else {
            return;
        };
        for pick in &list {
            let row = adw::ActionRow::builder()
                .title(&pick.person.name)
                .subtitle(pick.person.mail.clone().unwrap_or_default())
                .use_markup(false)
                .activatable(true)
                .build();
            row.add_prefix(
                &ui.context
                    .avatar(Some(&pick.person.user_id), &pick.person.name, 32),
            );
            let (weak, pick) = (Rc::downgrade(self), pick.clone());
            row.connect_activated(move |_| {
                if let Some(form) = weak.upgrade() {
                    form.add(pick.clone());
                }
            });
            self.suggestions.append(&row);
        }
        self.suggestions.set_visible(!list.is_empty());
        *self.shown.borrow_mut() = list;
    }

    fn add(self: &Rc<Self>, pick: Pick) {
        {
            let mut picked = self.picked.borrow_mut();
            if picked
                .iter()
                .all(|other| other.person.user_id != pick.person.user_id)
            {
                picked.push(pick);
            }
        }
        self.entry.set_text("");
        self.error.set_visible(false);
        self.draw_picked();
        self.entry.grab_focus();
    }

    fn draw_picked(self: &Rc<Self>) {
        self.picked_list.remove_all();
        let Some(ui) = self.ui.upgrade() else {
            return;
        };
        for (index, pick) in self.picked.borrow().iter().enumerate() {
            let row = adw::ActionRow::builder()
                .title(&pick.person.name)
                .subtitle(pick.person.mail.clone().unwrap_or_default())
                .use_markup(false)
                .build();
            row.add_prefix(
                &ui.context
                    .avatar(Some(&pick.person.user_id), &pick.person.name, 32),
            );
            let remove = gtk::Button::builder()
                .icon_name("list-remove-symbolic")
                .tooltip_text(gettext("Remove"))
                .valign(gtk::Align::Center)
                .css_classes(["flat"])
                .build();
            let weak = Rc::downgrade(self);
            remove.connect_clicked(move |_| {
                if let Some(form) = weak.upgrade() {
                    form.picked.borrow_mut().remove(index);
                    form.draw_picked();
                    form.entry.grab_focus();
                }
            });
            row.add_suffix(&remove);
            self.picked_list.append(&row);
        }
        self.picked_list
            .set_visible(!self.picked.borrow().is_empty());
    }

    fn send(self: &Rc<Self>) {
        let people: Vec<Invitee> = self
            .picked
            .borrow()
            .iter()
            .map(|pick| Invitee {
                user_id: Some(pick.person.user_id.clone()),
                name: pick.person.name.clone(),
                mail: pick.person.mail.clone(),
            })
            .collect();
        if people.is_empty() {
            self.fail(&calendar::forward_no_people());
            return;
        }
        let Some(ui) = self.ui.upgrade() else {
            return;
        };
        self.error.set_visible(false);
        self.forward.set_sensitive(false);
        let comment = self.note.text().trim().to_owned();
        let form = self.clone();
        glib::spawn_future_local(async move {
            let outcome = ui
                .context
                .backend
                .forward_event(&form.event, form.series, people, comment)
                .await;
            match outcome {
                Ok(()) => {
                    form.dialog.close();
                    ui.notice(&if form.series {
                        gettext("Series forwarded")
                    } else {
                        gettext("Meeting forwarded")
                    });
                }
                Err(message) => {
                    form.forward.set_sensitive(true);
                    form.fail(&message);
                }
            }
        });
    }

    fn fail(&self, message: &str) {
        self.error.set_text(message);
        self.error.set_visible(true);
    }
}
