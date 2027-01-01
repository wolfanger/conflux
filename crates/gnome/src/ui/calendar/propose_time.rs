//! Propose New Time, as Rusty Teams' `propose_time_dialog.rs`: the organizer gets your answer,
//! Tentative or Decline, with another time and a message.

use std::rc::Rc;

use adw::prelude::*;
use chatsvc::{CalendarEvent, Reply};
use chrono::Local;
use gtk::glib;

use super::CalendarUi;
use super::when::When;
use crate::calendar;
use crate::i18n::{gettext, pgettext, tr};

pub fn show(ui: &Rc<CalendarUi>, event: &CalendarEvent) {
    let local = |at: chrono::DateTime<chrono::Utc>| at.with_timezone(&Local).naive_local();
    let (start, end) = (local(event.start), local(event.end));
    let dialog = adw::Dialog::builder()
        .title(gettext("Propose New Time"))
        .content_width(480)
        .build();
    let cancel = gtk::Button::builder().label(gettext("Cancel")).build();
    let send = gtk::Button::builder()
        .label(gettext("Send"))
        .css_classes(["suggested-action"])
        .sensitive(false)
        .build();
    let header = adw::HeaderBar::builder()
        .show_start_title_buttons(false)
        .show_end_title_buttons(false)
        .build();
    header.pack_start(&cancel);
    header.pack_end(&send);
    let error = adw::Banner::new("");
    // The server's words, as written.
    error.set_use_markup(false);
    let page = adw::PreferencesPage::new();
    let view = adw::ToolbarView::new();
    view.add_top_bar(&header);
    view.add_top_bar(&error);
    view.set_content(Some(&page));
    dialog.set_child(Some(&view));
    {
        let dialog = dialog.downgrade();
        cancel.connect_clicked(move |_| {
            if let Some(dialog) = dialog.upgrade() {
                dialog.close();
            }
        });
    }

    let time = adw::PreferencesGroup::builder()
        .title(glib::markup_escape_text(&calendar::subject(event)))
        .description(gettext(
            "The organizer gets your proposal and decides. Until then, the meeting stays as it is.",
        ))
        .build();
    let when = When::new(start, end.time());
    when.add_to(&time);
    page.add(&time);

    let answer = adw::PreferencesGroup::builder()
        .title(gettext("Your Answer to the Current Time"))
        .build();
    let answers = adw::ToggleGroup::builder()
        .halign(gtk::Align::Start)
        .build();
    for (name, label) in [
        (
            "tentative",
            pgettext("answer to an invitation", "Tentative"),
        ),
        ("decline", gettext("Decline")),
    ] {
        answers.add(adw::Toggle::builder().name(name).label(label).build());
    }
    answers.set_active_name(Some("tentative"));
    answer.add(&answers);
    page.add(&answer);

    let message = adw::PreferencesGroup::new();
    let note = adw::EntryRow::builder()
        .title(gettext("Add a message (optional)"))
        .build();
    message.add(&note);
    page.add(&message);

    let when = Rc::new(when);
    {
        // The time it has already is no proposal.
        let opened = when.picked();
        let (weak, send) = (Rc::downgrade(&when), send.downgrade());
        when.connect_changed(Rc::new(move || {
            if let (Some(when), Some(send)) = (weak.upgrade(), send.upgrade()) {
                send.set_sensitive(when.picked() != opened);
            }
        }));
    }
    let (ui_weak, event, weak) = (Rc::downgrade(ui), event.clone(), dialog.downgrade());
    send.connect_clicked(move |send| {
        let (Some(ui), Some((date, start, end))) = (ui_weak.upgrade(), when.picked()) else {
            return;
        };
        let time = match calendar::moments(date, start, end, &Local) {
            Ok((start, end)) => chatsvc::ProposedTime { start, end },
            Err(problem) => {
                error.set_title(&problem);
                error.set_revealed(true);
                return;
            }
        };
        let reply = match answers.active_name().as_deref() {
            Some("decline") => Reply::Decline,
            _ => Reply::Tentative,
        };
        let comment = note.text().trim().to_owned();
        error.set_revealed(false);
        // Nothing changes while it is sent, and it cannot go out twice.
        let form = [
            page.clone().upcast::<gtk::Widget>(),
            cancel.clone().upcast(),
            send.clone().upcast(),
        ];
        form.iter().for_each(|part| part.set_sensitive(false));
        let (event, dialog, error) = (event.clone(), weak.clone(), error.clone());
        glib::spawn_future_local(async move {
            let backend = &ui.context.backend;
            let sent = backend.propose_new_time(&event, reply, time, comment).await;
            let dialog = dialog.upgrade();
            match sent {
                Ok(()) => {
                    if let Some(dialog) = dialog {
                        dialog.close();
                    }
                    ui.notice(&gettext("New time proposed"));
                    ui.changed();
                }
                Err(problem) => {
                    error.set_title(&problem);
                    error.set_revealed(true);
                    form.iter().for_each(|part| part.set_sensitive(true));
                    if !dialog.is_some_and(|dialog| dialog.is_mapped()) {
                        // Closed with Escape while it was sent, or the window is hidden.
                        ui.notice(&tr!("New time not proposed: {error}", error = problem));
                    }
                }
            }
        });
    });
    dialog.present(Some(&ui.content));
}
