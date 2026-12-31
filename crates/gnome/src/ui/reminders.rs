//! The Reminders list: what is due, what comes and what is completed, as Rusty Teams' Reminders
//! view.

use std::rc::Rc;

use adw::prelude::*;
use chrono::Utc;
use gtk::glib;
use store::ReminderRecord;

use super::Ctx;
use crate::format::{self, Clock};
use crate::i18n::{gettext, tr};
use crate::reminders;

type Open = Rc<dyn Fn(&str, &str)>;

struct List {
    context: Ctx,
    dialog: adw::Dialog,
    view: adw::ToolbarView,
    toasts: adw::ToastOverlay,
    open: Open,
}

/// `open` shows a message: its conversation and its id.
pub fn show(context: &Ctx, parent: &impl IsA<gtk::Widget>, open: impl Fn(&str, &str) + 'static) {
    let view = adw::ToolbarView::new();
    view.add_top_bar(&adw::HeaderBar::new());
    let toasts = adw::ToastOverlay::new();
    toasts.set_child(Some(&view));
    let dialog = adw::Dialog::builder()
        .title(gettext("Reminders"))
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
    });
    list.draw(&[]);
    // The buttons hold it weakly: the dialog keeps it until it closes.
    let owner = std::cell::RefCell::new(Some(list.clone()));
    dialog.connect_closed(move |_| {
        owner.borrow_mut().take();
    });
    dialog.present(Some(parent));
    glib::spawn_future_local(async move {
        match list.context.backend.sync_reminders().await {
            Ok(completed) => list.draw(&completed),
            Err(reason) => {
                log::warn!("reminders not listed: {reason}");
                list.toasts
                    .add_toast(adw::Toast::new(&gettext("Could Not Update Reminders")));
            }
        }
    });
}

/// The notification's and the row's title.
pub fn author(record: &ReminderRecord) -> String {
    record
        .author_name
        .clone()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| gettext("Reminder"))
}

impl List {
    fn draw(self: &Rc<Self>, completed: &[ReminderRecord]) {
        let now = Utc::now();
        let (due, upcoming): (Vec<_>, Vec<_>) = self
            .context
            .backend
            .reminders()
            .into_iter()
            .partition(|one| one.remind_at <= now);
        if due.is_empty() && upcoming.is_empty() && completed.is_empty() {
            let empty = adw::StatusPage::builder()
                .icon_name("alarm-symbolic")
                .title(gettext("No Reminders"))
                .description(gettext("Use Remind Me in the menu of a message."))
                .build();
            self.view.set_content(Some(&empty));
            return;
        }
        let page = adw::PreferencesPage::new();
        for (title, records, open) in [
            (gettext("Due"), due.as_slice(), true),
            (gettext("Upcoming"), upcoming.as_slice(), true),
            (gettext("Completed"), completed, false),
        ] {
            if records.is_empty() {
                continue;
            }
            let group = adw::PreferencesGroup::builder().title(title).build();
            for record in records {
                group.add(&self.row(record, open, completed));
            }
            page.add(&group);
        }
        self.view.set_content(Some(&page));
    }

    fn row(
        self: &Rc<Self>,
        record: &ReminderRecord,
        pending: bool,
        completed: &[ReminderRecord],
    ) -> adw::ActionRow {
        let row = adw::ActionRow::builder()
            .use_markup(false)
            .title(tr!(
                "{name}: {text}",
                name = author(record),
                text = format::one_line(&record.preview)
            ))
            .title_lines(2)
            .subtitle(reminders::when(record.remind_at, Clock::current()))
            .activatable(true)
            .build();
        let (open, dialog) = (self.open.clone(), self.dialog.downgrade());
        let (chat, message) = (record.conversation_id.clone(), record.message_id.clone());
        row.connect_activated(move |_| {
            if let Some(dialog) = dialog.upgrade() {
                dialog.close();
            }
            open(&chat, &message);
        });
        if !pending {
            return row;
        }
        for (icon, label, complete) in [
            ("object-select-symbolic", gettext("Complete"), true),
            ("user-trash-symbolic", gettext("Remove Reminder"), false),
        ] {
            let button = gtk::Button::builder()
                .icon_name(icon)
                .tooltip_text(label)
                .valign(gtk::Align::Center)
                .css_classes(["flat"])
                .build();
            let (list, record) = (Rc::downgrade(self), record.clone());
            let completed = completed.to_vec();
            button.connect_clicked(move |button| {
                let Some(list) = list.upgrade() else {
                    return;
                };
                button.set_sensitive(false);
                let (button, record) = (button.clone(), record.clone());
                let mut completed = completed.clone();
                glib::spawn_future_local(async move {
                    let outcome = list
                        .context
                        .backend
                        .end_reminder(&record.conversation_id, &record.message_id, complete)
                        .await;
                    match outcome {
                        Ok(()) => {
                            if complete {
                                completed.insert(0, record);
                            }
                            list.draw(&completed);
                        }
                        Err(reason) => {
                            log::warn!("reminder not changed: {reason}");
                            button.set_sensitive(true);
                            list.toasts.add_toast(adw::Toast::new(&gettext(
                                "Couldn't change the reminder.",
                            )));
                        }
                    }
                });
            });
            row.add_suffix(&button);
        }
        row
    }
}
