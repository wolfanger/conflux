//! A meeting's details, as Rusty Teams' `calendar_event_dialog.rs` shows them: when, Join,
//! Copy join info, Chat with participants, your answer (Accept, Tentative, Decline), the
//! organizer, the attendees with their answers and the description. Teams' list leaves the
//! roster and the description out, so they are fetched when the dialog opens.

use std::rc::Rc;

use adw::prelude::*;
use chatsvc::{CalendarEvent, Reply, ResponseType};
use chrono::Local;
use gtk::glib;

use super::CalendarUi;
use crate::calendar;

pub fn show(ui: &Rc<CalendarUi>, event: &CalendarEvent) {
    let dialog = adw::Dialog::builder()
        .title("Meeting details")
        .content_width(460)
        .content_height(560)
        .build();
    let page = adw::PreferencesPage::new();
    let view = adw::ToolbarView::new();
    view.add_top_bar(&adw::HeaderBar::new());
    view.set_content(Some(&page));
    dialog.set_child(Some(&view));
    fill(ui, &dialog, &page, event);
    dialog.present(Some(&ui.content));
    if ui.context.backend.demo {
        return;
    }
    let (ui, event) = (ui.clone(), event.clone());
    glib::spawn_future_local(async move {
        match ui.context.backend.event_details(&event).await {
            Ok(detailed) => fill(&ui, &dialog, &page, &detailed),
            Err(error) => log::debug!("meeting details not loaded: {error}"),
        }
    });
}

fn fill(
    ui: &Rc<CalendarUi>,
    dialog: &adw::Dialog,
    page: &adw::PreferencesPage,
    event: &CalendarEvent,
) {
    while let Some(group) = first_group(page) {
        page.remove(&group);
    }
    let summary = adw::PreferencesGroup::new();
    let heading = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(6)
        .build();
    heading.append(
        &gtk::Label::builder()
            .label(calendar::subject(event))
            .wrap(true)
            .xalign(0.0)
            .css_classes(["title-2"])
            .build(),
    );
    let mut when = calendar::when_label(event, &Local);
    if event.series {
        when.push_str(" · Series");
    }
    heading.append(
        &gtk::Label::builder()
            .label(when)
            .wrap(true)
            .xalign(0.0)
            .css_classes(["dim-label"])
            .build(),
    );
    if let Some(location) = event.location.as_deref().filter(|text| !text.is_empty()) {
        heading.append(
            &gtk::Label::builder()
                .label(location)
                .wrap(true)
                .xalign(0.0)
                .css_classes(["dim-label"])
                .build(),
        );
    }
    let actions = gtk::Box::builder().spacing(6).margin_top(6).build();
    if let Some(url) = calendar::join_url(event) {
        let join = gtk::Button::builder()
            .label("Join")
            .css_classes(["suggested-action", "pill"])
            .build();
        let (ui_weak, event_copy, dialog_copy) = (Rc::downgrade(ui), event.clone(), dialog.clone());
        join.connect_clicked(move |_| {
            dialog_copy.close();
            if let Some(ui) = ui_weak.upgrade() {
                ui.join(&event_copy);
            }
        });
        actions.append(&join);
        let copy = gtk::Button::builder()
            .label("Copy join info")
            .css_classes(["pill"])
            .build();
        let (text, ui_weak) = (
            chatsvc::join_info_text(url, event.dial_in.as_ref()),
            Rc::downgrade(ui),
        );
        copy.connect_clicked(move |button| {
            button.clipboard().set_text(&text);
            if let Some(ui) = ui_weak.upgrade() {
                ui.notice("Join info copied");
            }
        });
        actions.append(&copy);
    }
    let chat = event
        .thread_id
        .as_deref()
        .filter(|id| ui.context.backend.store.chat(id).ok().flatten().is_some());
    if let Some(thread_id) = chat {
        let open = gtk::Button::builder()
            .label("Chat with participants")
            .css_classes(["pill"])
            .build();
        let (ui_weak, thread_id, dialog_copy) =
            (Rc::downgrade(ui), thread_id.to_owned(), dialog.clone());
        open.connect_clicked(move |_| {
            dialog_copy.close();
            if let Some(ui) = ui_weak.upgrade() {
                ui.open_chat(&thread_id);
            }
        });
        actions.append(&open);
    }
    if actions.first_child().is_some() {
        heading.append(&actions);
    }
    summary.add(&heading);
    page.add(&summary);

    if calendar::can_respond(event) {
        let rsvp = adw::PreferencesGroup::builder().title("RSVP").build();
        let answers = adw::ToggleGroup::builder()
            .halign(gtk::Align::Start)
            .build();
        for (name, label) in [
            ("accept", "Accept"),
            ("tentative", "Tentative"),
            ("decline", "Decline"),
        ] {
            answers.add(adw::Toggle::builder().name(name).label(label).build());
        }
        let current = match event.response {
            ResponseType::Accepted => Some("accept"),
            ResponseType::Tentative => Some("tentative"),
            ResponseType::Declined => Some("decline"),
            _ => None,
        };
        answers.set_active_name(current);
        if current.is_none() {
            // No answer yet: nothing pressed until you pick one.
            answers.set_active(gtk::INVALID_LIST_POSITION);
        }
        let (ui_weak, event_copy, dialog_copy) = (Rc::downgrade(ui), event.clone(), dialog.clone());
        answers.connect_active_name_notify(move |answers| {
            let reply = match answers.active_name().as_deref() {
                Some("accept") => Reply::Accept,
                Some("tentative") => Reply::Tentative,
                Some("decline") => Reply::Decline,
                _ => return,
            };
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            if reply == Reply::Decline {
                dialog_copy.close();
            }
            let event = event_copy.clone();
            glib::spawn_future_local(async move {
                match ui.context.backend.respond(&event, reply).await {
                    Ok(()) => ui.changed(),
                    Err(error) => {
                        log::warn!("answer not sent: {error}");
                        ui.notice(crate::backend::RESPONSE_FAILED);
                    }
                }
            });
        });
        rsvp.add(&answers);
        page.add(&rsvp);
    }

    let people = adw::PreferencesGroup::builder().title("Attendees").build();
    if let Some(organizer) = event.organizer_name.as_deref() {
        let row = adw::ActionRow::builder()
            .title(organizer)
            .subtitle("Organizer")
            .use_markup(false)
            .build();
        row.add_prefix(&adw::Avatar::new(32, Some(organizer), true));
        people.add(&row);
    }
    let attendees: Vec<_> = event
        .attendees
        .iter()
        .filter(|attendee| attendee.response != ResponseType::Organizer)
        .collect();
    if !attendees.is_empty() {
        let accepted = attendees
            .iter()
            .filter(|attendee| attendee.response == ResponseType::Accepted)
            .count();
        people.set_description(Some(&format!("{accepted} of {} accepted", attendees.len())));
    }
    for attendee in attendees {
        let row = adw::ActionRow::builder()
            .title(&attendee.name)
            .subtitle(format!(
                "{} · {}",
                calendar::response_label(attendee.response),
                if attendee.required {
                    "Required"
                } else {
                    "Optional"
                }
            ))
            .use_markup(false)
            .build();
        row.add_prefix(&adw::Avatar::new(32, Some(&attendee.name), true));
        people.add(&row);
    }
    if people.first_child().is_some()
        && (event.organizer_name.is_some() || !event.attendees.is_empty())
    {
        page.add(&people);
    }

    let description = event
        .body_html
        .as_deref()
        .map(chatsvc::strip_html)
        .or_else(|| event.body_preview.clone())
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty());
    if let Some(text) = description {
        let group = adw::PreferencesGroup::builder().title("Details").build();
        group.add(
            &gtk::Label::builder()
                .label(text)
                .wrap(true)
                .xalign(0.0)
                .selectable(true)
                .build(),
        );
        page.add(&group);
    }

    // Your own entries and meetings: delete; for a meeting with people, Teams sends them the
    // cancellation. Invitations from others are declined instead.
    if event.response == ResponseType::Organizer {
        let group = adw::PreferencesGroup::new();
        let label = if event.attendees.len() > 1 {
            "Cancel meeting"
        } else {
            "Delete"
        };
        let delete = gtk::Button::builder()
            .label(label)
            .halign(gtk::Align::Start)
            .css_classes(["destructive-action", "pill"])
            .build();
        let (ui_weak, event_copy, dialog_copy) = (Rc::downgrade(ui), event.clone(), dialog.clone());
        delete.connect_clicked(move |_| {
            if let Some(ui) = ui_weak.upgrade() {
                confirm_delete(&ui, &dialog_copy, &event_copy, label);
            }
        });
        group.add(&delete);
        page.add(&group);
    }
}

fn first_group(page: &adw::PreferencesPage) -> Option<adw::PreferencesGroup> {
    // A page's groups live in its scrolled box; `group(0)` is not in this libadwaita version,
    // so walk the tree.
    fn find(widget: &gtk::Widget) -> Option<adw::PreferencesGroup> {
        let mut child = widget.first_child();
        while let Some(current) = child {
            if let Ok(group) = current.clone().downcast::<adw::PreferencesGroup>() {
                return Some(group);
            }
            if let Some(found) = find(&current) {
                return Some(found);
            }
            child = current.next_sibling();
        }
        None
    }
    find(page.upcast_ref())
}

fn confirm_delete(ui: &Rc<CalendarUi>, details: &adw::Dialog, event: &CalendarEvent, label: &str) {
    let body = if label == "Cancel meeting" {
        "Everyone invited gets a cancellation."
    } else {
        "It is removed from your calendar."
    };
    let alert = adw::AlertDialog::new(Some(&format!("{label}?")), Some(body));
    alert.add_response("keep", "Keep");
    alert.add_response("delete", label);
    alert.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
    alert.set_default_response(Some("keep"));
    alert.set_close_response("keep");
    let (ui_weak, event, details) = (Rc::downgrade(ui), event.clone(), details.clone());
    alert.connect_response(Some("delete"), move |_, _| {
        details.close();
        let Some(ui) = ui_weak.upgrade() else {
            return;
        };
        let event = event.clone();
        glib::spawn_future_local(async move {
            match ui.context.backend.delete_event(&event).await {
                Ok(()) => ui.changed(),
                Err(error) => {
                    log::warn!("meeting not deleted: {error}");
                    ui.notice(crate::backend::DELETE_FAILED);
                }
            }
        });
    });
    alert.present(Some(&ui.content));
}
