//! A meeting's details, as Rusty Teams' `calendar_event_dialog.rs` shows them: when, Join,
//! Copy join info, Chat with participants, your answer (Accept, Tentative, Decline), the
//! organizer, the attendees with their answers and the description. Teams' list leaves the
//! roster and the description out, so they are fetched when the dialog opens.

use std::cell::Cell;
use std::rc::Rc;

use adw::prelude::*;
use chatsvc::{CalendarEvent, Reply, ResponseType};
use chrono::Local;
use gtk::glib;

use super::CalendarUi;
use crate::calendar;
use crate::format::Clock;
use crate::i18n::{gettext, pgettext, tr};

pub fn show(ui: &Rc<CalendarUi>, event: &CalendarEvent) {
    let dialog = adw::Dialog::builder()
        .title(gettext("Meeting Details"))
        .content_width(460)
        .content_height(560)
        .build();
    let page = adw::PreferencesPage::new();
    let view = adw::ToolbarView::new();
    view.add_top_bar(&adw::HeaderBar::new());
    view.set_content(Some(&page));
    dialog.set_child(Some(&view));
    // The answer sent from this dialog, kept when it is rebuilt with the details.
    let sent: Answered = Rc::default();
    let demo = ui.context.backend.demo;
    fill(ui, &dialog, &page, event, demo, &sent);
    dialog.present(Some(&ui.content));
    if demo {
        return;
    }
    let (ui, event) = (ui.clone(), event.clone());
    glib::spawn_future_local(async move {
        match ui.context.backend.event_details(&event).await {
            Ok(detailed) => fill(&ui, &dialog, &page, &detailed, true, &sent),
            Err(error) => log::debug!("meeting details not loaded: {error}"),
        }
    });
}

type Answered = Rc<Cell<Option<ResponseType>>>;

/// `loaded`: the attendees are known (the list leaves them out), so Delete can say whether
/// Teams sends a cancellation.
fn fill(
    ui: &Rc<CalendarUi>,
    dialog: &adw::Dialog,
    page: &adw::PreferencesPage,
    event: &CalendarEvent,
    loaded: bool,
    sent: &Answered,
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
    let mut when = calendar::when_label(event, &Local, Clock::current());
    if event.series {
        when = tr!("{when} · Series", when = when);
    }
    heading.append(
        &gtk::Label::builder()
            .label(when)
            .wrap(true)
            .xalign(0.0)
            .css_classes(["dimmed"])
            .build(),
    );
    if let Some(location) = event.location.as_deref().filter(|text| !text.is_empty()) {
        heading.append(
            &gtk::Label::builder()
                .label(location)
                .wrap(true)
                .xalign(0.0)
                .css_classes(["dimmed"])
                .build(),
        );
    }
    // Below each other where they do not fit in one line.
    let actions = adw::WrapBox::builder()
        .child_spacing(6)
        .line_spacing(6)
        .margin_top(6)
        .build();
    if let Some(url) = calendar::join_url(event) {
        let join = gtk::Button::builder()
            .label(gettext("Join"))
            .css_classes(["suggested-action", "pill"])
            .build();
        let (ui_weak, event_copy, dialog_copy) =
            (Rc::downgrade(ui), event.clone(), dialog.downgrade());
        join.connect_clicked(move |_| {
            if let Some(dialog) = dialog_copy.upgrade() {
                dialog.close();
            }
            if let Some(ui) = ui_weak.upgrade() {
                ui.join(&event_copy);
            }
        });
        actions.append(&join);
        let copy = gtk::Button::builder()
            .label(gettext("Copy Join Info"))
            .css_classes(["pill"])
            .build();
        let (text, ui_weak) = (
            chatsvc::join_info_text(url, event.dial_in.as_ref()),
            Rc::downgrade(ui),
        );
        copy.connect_clicked(move |button| {
            button.clipboard().set_text(&text);
            if let Some(ui) = ui_weak.upgrade() {
                ui.notice(&gettext("Join info copied"));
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
            .label(gettext("Chat With Participants"))
            .css_classes(["pill"])
            .build();
        let (ui_weak, thread_id, dialog_copy) =
            (Rc::downgrade(ui), thread_id.to_owned(), dialog.downgrade());
        open.connect_clicked(move |_| {
            if let Some(dialog) = dialog_copy.upgrade() {
                dialog.close();
            }
            if let Some(ui) = ui_weak.upgrade() {
                ui.open_chat(&thread_id);
            }
        });
        actions.append(&open);
    }
    if loaded && calendar::can_edit(event) {
        let edit = gtk::Button::builder()
            .label(gettext("Edit"))
            .css_classes(["pill"])
            .build();
        let (ui_weak, event_copy, dialog_copy) =
            (Rc::downgrade(ui), event.clone(), dialog.downgrade());
        edit.connect_clicked(move |button| {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            button.set_sensitive(false);
            let (button, event, dialog) = (button.clone(), event_copy.clone(), dialog_copy.clone());
            glib::spawn_future_local(async move {
                let edit = ui.context.backend.event_for_edit(&event).await;
                button.set_sensitive(true);
                // Closed while it was read: no longer wanted.
                let Some(dialog) = dialog.upgrade().filter(|dialog| dialog.is_mapped()) else {
                    return;
                };
                match edit {
                    Ok(edit) => {
                        dialog.close();
                        super::new_meeting::edit(&ui, edit);
                    }
                    Err(error) => {
                        ui.notice(&error);
                    }
                }
            });
        });
        actions.append(&edit);
    }
    if actions.first_child().is_some() {
        heading.append(&actions);
    }
    summary.add(&heading);
    page.add(&summary);

    if calendar::can_respond(event) {
        let rsvp = adw::PreferencesGroup::builder()
            .title(gettext("RSVP"))
            .build();
        let answers = adw::ToggleGroup::builder()
            .halign(gtk::Align::Start)
            .build();
        for (name, label) in [
            ("accept", gettext("Accept")),
            (
                "tentative",
                pgettext("answer to an invitation", "Tentative"),
            ),
            ("decline", gettext("Decline")),
        ] {
            answers.add(adw::Toggle::builder().name(name).label(label).build());
        }
        let current = match sent.get().unwrap_or(event.response) {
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
        let (ui_weak, event_copy, dialog_copy, sent) = (
            Rc::downgrade(ui),
            event.clone(),
            dialog.downgrade(),
            sent.clone(),
        );
        answers.connect_active_name_notify(move |answers| {
            let (reply, response) = match answers.active_name().as_deref() {
                Some("accept") => (Reply::Accept, ResponseType::Accepted),
                Some("tentative") => (Reply::Tentative, ResponseType::Tentative),
                Some("decline") => (Reply::Decline, ResponseType::Declined),
                _ => return,
            };
            sent.set(Some(response));
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            if reply == Reply::Decline
                && let Some(dialog) = dialog_copy.upgrade()
            {
                dialog.close();
            }
            let event = event_copy.clone();
            glib::spawn_future_local(async move {
                match ui.context.backend.respond(&event, reply).await {
                    Ok(()) => ui.changed(),
                    Err(error) => {
                        log::warn!("answer not sent: {error}");
                        ui.notice(&crate::backend::response_failed());
                    }
                }
            });
        });
        rsvp.add(&answers);
        if calendar::can_propose_time(event, &Local, chrono::Utc::now()) {
            let propose = gtk::Button::builder()
                .label(gettext("Propose New Time…"))
                .halign(gtk::Align::Start)
                .margin_top(12)
                .css_classes(["pill"])
                .build();
            let (ui_weak, event, dialog) = (Rc::downgrade(ui), event.clone(), dialog.downgrade());
            propose.connect_clicked(move |_| {
                if let Some(dialog) = dialog.upgrade() {
                    dialog.close();
                }
                if let Some(ui) = ui_weak.upgrade() {
                    super::propose_time::show(&ui, &event);
                }
            });
            rsvp.add(&propose);
        }
        page.add(&rsvp);
    }

    let people = adw::PreferencesGroup::builder()
        .title(gettext("Attendees"))
        .build();
    if let Some(organizer) = event.organizer_name.as_deref() {
        let row = adw::ActionRow::builder()
            .title(organizer)
            .subtitle(gettext("Organizer"))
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
        people.set_description(Some(&tr!(
            "{accepted} of {total} accepted",
            accepted = accepted,
            total = attendees.len(),
        )));
    }
    for attendee in attendees {
        let row = adw::ActionRow::builder()
            .title(&attendee.name)
            .subtitle(tr!(
                "{response} · {attendance}",
                response = calendar::response_label(attendee.response),
                attendance = if attendee.required {
                    gettext("Required")
                } else {
                    gettext("Optional")
                },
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
        let group = adw::PreferencesGroup::builder()
            .title(gettext("Details"))
            .build();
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

    // Meetings others organize go on to more people, as in Rusty Teams' details.
    let choices = calendar::forward_choices(event);
    if !choices.is_empty() {
        let group = adw::PreferencesGroup::new();
        let buttons = adw::WrapBox::builder()
            .child_spacing(12)
            .line_spacing(6)
            .build();
        for (label, series) in choices {
            let button = gtk::Button::builder()
                .label(label)
                .css_classes(["pill"])
                .build();
            let (ui_weak, event_copy, dialog_copy) =
                (Rc::downgrade(ui), event.clone(), dialog.downgrade());
            button.connect_clicked(move |_| {
                if let (Some(ui), Some(dialog)) = (ui_weak.upgrade(), dialog_copy.upgrade()) {
                    super::forward::show(&ui, &dialog, &event_copy, series);
                }
            });
            buttons.append(&button);
        }
        group.add(&buttons);
        page.add(&group);
    }

    // Your own entries and meetings: delete; for a meeting with people, Teams sends them the
    // cancellation. Invitations from others are declined instead.
    if event.response == ResponseType::Organizer {
        let group = adw::PreferencesGroup::new();
        // Outlook often lists the organizer as an attendee: only someone else gets a cancellation.
        let invited = !event.cancelled
            && event
                .attendees
                .iter()
                .any(|attendee| !event.is_organizer(attendee));
        let label = delete_label(invited);
        let delete = gtk::Button::builder()
            .label(label)
            .halign(gtk::Align::Start)
            .sensitive(loaded)
            .css_classes(["destructive-action", "pill"])
            .build();
        let (ui_weak, event_copy, dialog_copy) =
            (Rc::downgrade(ui), event.clone(), dialog.downgrade());
        delete.connect_clicked(move |_| {
            if let (Some(ui), Some(dialog)) = (ui_weak.upgrade(), dialog_copy.upgrade()) {
                confirm_delete(&ui, &dialog, &event_copy, invited);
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

/// Cancel Meeting when someone else is invited, else Delete.
fn delete_label(invited: bool) -> String {
    if invited {
        gettext("Cancel Meeting")
    } else {
        gettext("Delete")
    }
}

fn confirm_delete(
    ui: &Rc<CalendarUi>,
    details: &adw::Dialog,
    event: &CalendarEvent,
    invited: bool,
) {
    let (heading, body) = if invited {
        (
            gettext("Cancel Meeting?"),
            gettext("Everyone invited gets a cancellation."),
        )
    } else {
        (
            gettext("Delete?"),
            gettext("It is removed from your calendar."),
        )
    };
    let alert = adw::AlertDialog::new(Some(&heading), Some(&body));
    let note = adw::EntryRow::builder()
        .title(gettext("Add a note (optional)"))
        .build();
    if invited {
        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["boxed-list"])
            .build();
        list.append(&note);
        alert.set_extra_child(Some(&list));
    }
    alert.add_response("keep", &gettext("Keep"));
    if event.series_master_id.is_some() {
        let (one, all) = if invited {
            (gettext("Cancel Occurrence"), gettext("Cancel Series"))
        } else {
            (gettext("Delete Occurrence"), gettext("Delete Series"))
        };
        alert.add_response("series", &all);
        alert.set_response_appearance("series", adw::ResponseAppearance::Destructive);
        alert.add_response("delete", &one);
    } else {
        alert.add_response("delete", &delete_label(invited));
    }
    alert.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
    alert.set_default_response(Some("keep"));
    alert.set_close_response("keep");
    let (ui_weak, event, details) = (Rc::downgrade(ui), event.clone(), details.downgrade());
    alert.connect_response(None, move |_, response| {
        let series = response == "series";
        if !series && response != "delete" {
            return;
        }
        let note = invited.then(|| note.text().trim().to_owned());
        if let Some(details) = details.upgrade() {
            details.close();
        }
        let Some(ui) = ui_weak.upgrade() else {
            return;
        };
        let event = event.clone();
        glib::spawn_future_local(async move {
            match ui.context.backend.delete_event(&event, note, series).await {
                Ok(()) => ui.changed(),
                Err(error) => {
                    log::warn!("meeting not deleted: {error}");
                    ui.notice(&crate::backend::delete_failed());
                }
            }
        });
    });
    alert.present(Some(&ui.content));
}
