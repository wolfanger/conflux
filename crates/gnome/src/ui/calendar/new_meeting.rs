//! New meeting, with the fields of Rusty Teams' `new_meeting_dialog.rs` (texts from its
//! `meeting.*` locale keys): title, people, date, start and end, repeat, show as and details.
//! Every meeting gets a Teams link. People come from your 1:1 chats, or type an email address.
//! Edit Meeting is the same form with the meeting in it.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use adw::prelude::*;
use chatsvc::ShowAs;
use chrono::{Datelike, Duration, Local, NaiveDate, NaiveDateTime, NaiveTime, Utc};
use gtk::glib;

use super::CalendarUi;
use crate::calendar::{self, FormValues, Invitee, MeetingEdit, RepeatChoice};
use crate::format::{self, Clock};
use crate::i18n::{gettext, tr};

const SHOW_AS: [ShowAs; 5] = ShowAs::ALL;

type WeakRedraw = Weak<dyn Fn()>;

pub fn show(ui: &Rc<CalendarUi>, at: Option<NaiveDateTime>) {
    let (start, end) = match at {
        Some(start) => (
            start,
            start + Duration::minutes(calendar::DEFAULT_LENGTH_MINUTES),
        ),
        None => calendar::default_window(Utc::now(), &Local),
    };
    open(ui, start, end, None);
}

/// Changes a meeting of yours.
pub fn edit(ui: &Rc<CalendarUi>, edit: MeetingEdit) {
    let was = edit.original(&Local);
    open(ui, was.local_start, was.local_end, Some(edit));
}

fn open(ui: &Rc<CalendarUi>, start: NaiveDateTime, end: NaiveDateTime, edit: Option<MeetingEdit>) {
    let editing = edit.is_some();
    let has_times = edit.as_ref().is_none_or(|edit| edit.has_times(&Local));
    let mut times = calendar::time_choices();
    // A meeting can start at any minute.
    if let Err(place) = times.binary_search(&start.time()) {
        times.insert(place, start.time());
    }
    let position =
        |time: NaiveTime| times.iter().position(|choice| *choice == time).unwrap_or(0) as u32;

    let dialog = adw::Dialog::builder()
        .title(if editing {
            gettext("Edit Meeting")
        } else {
            gettext("New Meeting")
        })
        .content_width(480)
        .content_height(640)
        .build();
    let cancel = gtk::Button::builder().label(gettext("Cancel")).build();
    let send = gtk::Button::builder()
        .label(gettext("Save"))
        .css_classes(["suggested-action"])
        .sensitive(false)
        .build();
    let header = adw::HeaderBar::builder()
        .show_start_title_buttons(false)
        .show_end_title_buttons(false)
        .build();
    header.pack_start(&cancel);
    header.pack_end(&send);
    let page = adw::PreferencesPage::new();
    let error = adw::Banner::new("");
    // The server's words, as written.
    error.set_use_markup(false);
    let view = adw::ToolbarView::new();
    view.add_top_bar(&header);
    view.add_top_bar(&error);
    view.set_content(Some(&page));
    dialog.set_child(Some(&view));

    let about = match &edit {
        None => gettext("Teams meeting link is added"),
        Some(_) if !has_times => {
            gettext("The times of this event can only be changed in Teams or Outlook")
        }
        Some(edit) if edit.event.series => {
            gettext("Only this meeting changes, the others of its series stay")
        }
        Some(_) => String::new(),
    };
    let main = adw::PreferencesGroup::builder().description(about).build();
    let title = adw::EntryRow::builder()
        .title(gettext("Add a Title"))
        .text(edit.as_ref().map_or("", |edit| edit.event.subject.as_str()))
        .build();
    main.add(&title);
    page.add(&main);

    // People: suggestions from your chats as you type; an address is taken as it is.
    let people_group = adw::PreferencesGroup::builder()
        .title(gettext("People"))
        .build();
    let people_entry = adw::EntryRow::builder()
        .title(gettext("Invite People"))
        .show_apply_button(true)
        .build();
    people_group.add(&people_entry);
    let invited: Rc<RefCell<Vec<Invitee>>> = Rc::new(RefCell::new(
        edit.as_ref()
            .map(|edit| edit.people.clone())
            .unwrap_or_default(),
    ));
    let invited_list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .margin_top(6)
        .visible(false)
        .build();
    people_group.add(&invited_list);
    let suggestions = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .margin_top(6)
        .visible(false)
        .build();
    people_group.add(&suggestions);
    page.add(&people_group);
    let backend = &ui.context.backend;
    let chats = backend.store.recent_chats(500).unwrap_or_default();
    let candidates: Vec<Invitee> =
        crate::calls::transfer_candidates(&chats, backend.me().as_deref(), None)
            .into_iter()
            .map(|candidate| Invitee {
                user_id: candidate.person.user_id().map(str::to_owned),
                name: candidate.person.name,
                mail: None,
            })
            .collect();

    let when = adw::PreferencesGroup::new();
    let date = Rc::new(RefCell::new(start.date()));
    let date_label = gtk::Label::new(Some(&format::day_with_year(start.date())));
    let picker = gtk::Calendar::new();
    select(&picker, start.date());
    let date_button = gtk::MenuButton::builder()
        .child(&date_label)
        .valign(gtk::Align::Center)
        .popover(&gtk::Popover::builder().child(&picker).build())
        .build();
    let date_row = adw::ActionRow::builder().title(gettext("Date")).build();
    date_row.add_suffix(&date_button);
    when.add(&date_row);
    let clock = Clock::current();
    let labels: Vec<String> = times.iter().map(|time| clock.time(*time)).collect();
    let label_refs: Vec<&str> = labels.iter().map(String::as_str).collect();
    let start_row = adw::ComboRow::builder()
        .title(gettext("Start"))
        .model(&gtk::StringList::new(&label_refs))
        .selected(position(start.time()))
        .build();
    let end_model = gtk::StringList::new(&[]);
    let end_row = adw::ComboRow::builder()
        .title(gettext("End"))
        .model(&end_model)
        .build();
    when.add(&start_row);
    when.add(&end_row);
    let repeat_labels: Vec<String> = RepeatChoice::ALL
        .iter()
        .map(|repeat| repeat.label())
        .collect();
    let repeat_labels: Vec<&str> = repeat_labels.iter().map(String::as_str).collect();
    let repeat_row = adw::ComboRow::builder()
        .title(gettext("Repeat"))
        .model(&gtk::StringList::new(&repeat_labels))
        // An edit leaves the series as it is.
        .visible(!editing)
        .build();
    when.add(&repeat_row);
    // The last day of the series: Teams' proposal until you pick another or none.
    let until: Rc<Cell<Option<NaiveDate>>> = Rc::default();
    let until_picked = Rc::new(Cell::new(false));
    let until_label = gtk::Label::new(None);
    let until_picker = gtk::Calendar::new();
    let no_end = gtk::Button::builder()
        .label(gettext("No End Date"))
        .css_classes(["flat"])
        .build();
    let until_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
    until_box.append(&until_picker);
    until_box.append(&no_end);
    let until_button = gtk::MenuButton::builder()
        .child(&until_label)
        .valign(gtk::Align::Center)
        .popover(&gtk::Popover::builder().child(&until_box).build())
        .build();
    let until_row = adw::ActionRow::builder()
        .title(gettext("Until"))
        .visible(false)
        .build();
    until_row.add_suffix(&until_button);
    when.add(&until_row);
    let show_until = {
        let (until, label) = (until.clone(), until_label.clone());
        move |day: Option<NaiveDate>| {
            until.set(day);
            label.set_label(&day.map_or_else(|| gettext("No End Date"), format::day_with_year));
        }
    };
    let propose_until: Rc<dyn Fn()> = {
        let (date, picked, show, row, picker, repeat_row) = (
            date.clone(),
            until_picked.clone(),
            show_until.clone(),
            until_row.downgrade(),
            until_picker.downgrade(),
            repeat_row.downgrade(),
        );
        Rc::new(move || {
            let (Some(row), Some(picker), Some(repeat_row)) =
                (row.upgrade(), picker.upgrade(), repeat_row.upgrade())
            else {
                return;
            };
            let repeat =
                RepeatChoice::ALL[repeat_row.selected() as usize % RepeatChoice::ALL.len()];
            row.set_visible(repeat != RepeatChoice::Never);
            if picked.get() {
                return;
            }
            let day = repeat.until(*date.borrow());
            if let Some(day) = day {
                select(&picker, day);
            }
            // Setting the picker is not a pick.
            picked.set(false);
            show(day);
        })
    };
    {
        let (picked, show, button) = (
            until_picked.clone(),
            show_until.clone(),
            until_button.downgrade(),
        );
        until_picker.connect_day_selected(move |picker| {
            let day = picker.date();
            picked.set(true);
            show(NaiveDate::from_ymd_opt(
                day.year(),
                day.month() as u32,
                day.day_of_month() as u32,
            ));
            if let Some(button) = button.upgrade() {
                button.popdown();
            }
        });
        let (picked, show, button) = (until_picked.clone(), show_until, until_button.downgrade());
        no_end.connect_clicked(move |_| {
            picked.set(true);
            show(None);
            if let Some(button) = button.upgrade() {
                button.popdown();
            }
        });
        let propose = propose_until.clone();
        repeat_row.connect_selected_notify(move |_| {
            // Another rhythm gets its own proposal.
            until_picked.set(false);
            propose();
        });
    }
    let shown_as = edit
        .as_ref()
        .map_or(ShowAs::Busy, |edit| edit.event.show_as);
    let show_as_labels: Vec<String> = SHOW_AS
        .iter()
        .map(|show_as| calendar::show_as_label(*show_as))
        .collect();
    let show_as_labels: Vec<&str> = show_as_labels.iter().map(String::as_str).collect();
    let show_as_row = adw::ComboRow::builder()
        .title(gettext("Show as"))
        .model(&gtk::StringList::new(&show_as_labels))
        .selected(
            SHOW_AS
                .iter()
                .position(|show_as| *show_as == shown_as)
                .unwrap_or(0) as u32,
        )
        .build();
    when.add(&show_as_row);
    for row in [
        date_row.upcast_ref::<gtk::Widget>(),
        start_row.upcast_ref(),
        end_row.upcast_ref(),
    ] {
        row.set_visible(has_times);
    }
    page.add(&when);

    let details_group = adw::PreferencesGroup::builder()
        .title(gettext("Details"))
        .description(match &edit {
            Some(edit) if !edit.details.is_empty() => {
                gettext("If you change them, they are sent as plain text")
            }
            _ => String::new(),
        })
        .build();
    let details = gtk::TextView::builder()
        .wrap_mode(gtk::WrapMode::WordChar)
        .top_margin(12)
        .bottom_margin(12)
        .left_margin(12)
        .right_margin(12)
        .height_request(100)
        .css_classes(["card"])
        .build();
    if let Some(edit) = &edit {
        details.buffer().set_text(&edit.details);
    }
    details_group.add(&details);
    page.add(&details_group);

    // The End list counts from the start: "10:30 (30 min)"; a new start keeps the length.
    let end_times: Rc<RefCell<Vec<NaiveTime>>> = Rc::default();
    let fill_end = {
        let (end_times, end_model, end_row) =
            (end_times.clone(), end_model.clone(), end_row.clone());
        move |start: NaiveTime, end: NaiveTime| {
            let after = calendar::end_choices(start, end);
            let labels: Vec<String> = after
                .iter()
                .map(|time| calendar::end_choice_label(start, *time, clock))
                .collect();
            let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
            end_model.splice(0, end_model.n_items(), &refs);
            end_row.set_selected(after.iter().position(|time| *time == end).unwrap_or(0) as u32);
            *end_times.borrow_mut() = after;
        }
    };
    fill_end(start.time(), end.time());
    {
        let (times, end_times, fill_end, end_row) = (
            times.clone(),
            end_times.clone(),
            fill_end.clone(),
            end_row.clone(),
        );
        let last_start = Rc::new(RefCell::new(start.time()));
        start_row.connect_selected_notify(move |row| {
            let Some(new_start) = times.get(row.selected() as usize).copied() else {
                return;
            };
            let old_start = last_start.replace(new_start);
            let old_end = end_times.borrow().get(end_row.selected() as usize).copied();
            let length =
                old_end.map_or(Duration::minutes(calendar::DEFAULT_LENGTH_MINUTES), |end| {
                    let length = end - old_start;
                    if length <= Duration::zero() {
                        length + Duration::days(1)
                    } else {
                        length
                    }
                });
            fill_end(new_start, new_start + length);
        });
    }
    {
        let (date, date_label, date_button) =
            (date.clone(), date_label.clone(), date_button.downgrade());
        picker.connect_day_selected(move |picker| {
            let picked = picker.date();
            if let Some(day) = NaiveDate::from_ymd_opt(
                picked.year(),
                picked.month() as u32,
                picked.day_of_month() as u32,
            ) {
                *date.borrow_mut() = day;
                date_label.set_label(&format::day_with_year(day));
                propose_until();
                if let Some(date_button) = date_button.upgrade() {
                    date_button.popdown();
                }
            }
        });
    }

    // People.
    let redraw_people: Rc<dyn Fn()> = {
        let (invited, invited_list, send, title) = (
            invited.clone(),
            invited_list.clone(),
            send.downgrade(),
            title.downgrade(),
        );
        // Weak: the rows' remove buttons must not keep the dialog alive.
        let redraw: Rc<RefCell<Option<WeakRedraw>>> = Rc::default();
        let redraw_for_rows = redraw.clone();
        let had_guests = edit.as_ref().is_some_and(MeetingEdit::has_guests);
        let draw: Rc<dyn Fn()> = Rc::new(move || {
            let (Some(send), Some(title)) = (send.upgrade(), title.upgrade()) else {
                return;
            };
            while let Some(child) = invited_list.first_child() {
                invited_list.remove(&child);
            }
            for (index, person) in invited.borrow().iter().enumerate() {
                let row = adw::ActionRow::builder()
                    .title(&person.name)
                    .subtitle(person.mail.clone().unwrap_or_default())
                    .use_markup(false)
                    .build();
                row.add_prefix(&adw::Avatar::new(28, Some(&person.name), true));
                let remove = gtk::Button::builder()
                    .icon_name("list-remove-symbolic")
                    .tooltip_text(gettext("Remove"))
                    .valign(gtk::Align::Center)
                    .css_classes(["flat"])
                    .build();
                let (invited, redraw) = (invited.clone(), redraw_for_rows.clone());
                remove.connect_clicked(move |_| {
                    invited.borrow_mut().remove(index);
                    let redraw = redraw.borrow().as_ref().and_then(Weak::upgrade);
                    if let Some(redraw) = redraw {
                        redraw();
                    }
                });
                row.add_suffix(&remove);
                invited_list.append(&row);
            }
            invited_list.set_visible(!invited.borrow().is_empty());
            // Teams sends an invitation when there are people, else it saves the event.
            // Someone taken off is told as well.
            send.set_label(
                &if had_guests || (editing && !invited.borrow().is_empty()) {
                    gettext("Send Update")
                } else if invited.borrow().is_empty() {
                    gettext("Save")
                } else {
                    gettext("Send")
                },
            );
            send.set_sensitive(!title.text().trim().is_empty());
        });
        *redraw.borrow_mut() = Some(Rc::downgrade(&draw));
        draw
    };
    let add_person = {
        let (invited, redraw_people, people_entry, suggestions) = (
            invited.clone(),
            redraw_people.clone(),
            people_entry.downgrade(),
            suggestions.downgrade(),
        );
        Rc::new(move |person: Invitee| {
            let (Some(people_entry), Some(suggestions)) =
                (people_entry.upgrade(), suggestions.upgrade())
            else {
                return;
            };
            let known = invited.borrow().iter().any(|other| {
                (other.user_id.is_some() && other.user_id == person.user_id)
                    || other.mail.as_deref().is_some_and(|known| {
                        let mail = person.mail.as_deref();
                        mail.is_some_and(|mail| mail.eq_ignore_ascii_case(known))
                    })
            });
            if !known {
                invited.borrow_mut().push(person);
            }
            people_entry.set_text("");
            suggestions.set_visible(false);
            redraw_people();
        })
    };
    {
        let (suggestions, add_person) = (suggestions.clone(), add_person.clone());
        people_entry.connect_changed(move |entry| {
            while let Some(child) = suggestions.first_child() {
                suggestions.remove(&child);
            }
            let query = entry.text().trim().to_lowercase();
            if query.is_empty() {
                suggestions.set_visible(false);
                return;
            }
            let matches: Vec<&Invitee> = candidates
                .iter()
                .filter(|person| person.name.to_lowercase().contains(&query))
                .take(5)
                .collect();
            for person in &matches {
                let row = adw::ActionRow::builder()
                    .title(&person.name)
                    .use_markup(false)
                    .activatable(true)
                    .build();
                row.add_prefix(&adw::Avatar::new(28, Some(&person.name), true));
                let (person, add_person) = ((*person).clone(), add_person.clone());
                row.connect_activated(move |_| add_person(person.clone()));
                suggestions.append(&row);
            }
            suggestions.set_visible(!matches.is_empty());
        });
    }
    {
        let add_person = add_person.clone();
        people_entry.connect_apply(move |entry| {
            let text = entry.text().trim().to_owned();
            if is_address(&text) {
                add_person(by_address(text));
            }
        });
    }
    {
        let redraw_people = redraw_people.clone();
        title.connect_changed(move |_| redraw_people());
    }

    if editing {
        redraw_people();
    }

    cancel.connect_clicked({
        let dialog = dialog.downgrade();
        move |_| {
            if let Some(dialog) = dialog.upgrade() {
                dialog.close();
            }
        }
    });
    let ui_weak = Rc::downgrade(ui);
    let (shown_dialog, focus_title, focus_cancel) = (dialog.clone(), title.clone(), cancel.clone());
    let dialog = dialog.downgrade();
    send.connect_clicked(move |send| {
        let Some(ui) = ui_weak.upgrade() else {
            return;
        };
        // A name or an address typed and not added yet.
        let typed = people_entry.text().trim().to_owned();
        if is_address(&typed) {
            add_person(by_address(typed));
        } else if !typed.is_empty() {
            error.set_title(&tr!("No email address found for {name}.", name = typed));
            error.set_revealed(true);
            return;
        }
        let (Some(start), Some(end)) = (
            times.get(start_row.selected() as usize).copied(),
            end_times.borrow().get(end_row.selected() as usize).copied(),
        ) else {
            return;
        };
        let buffer = details.buffer();
        let first = *date.borrow();
        let repeat = RepeatChoice::ALL[repeat_row.selected() as usize % RepeatChoice::ALL.len()];
        let values = FormValues {
            subject: title.text().to_string(),
            date: first,
            start,
            end,
            repeat: repeat.starting(first),
            repeat_until: until.get().filter(|_| repeat != RepeatChoice::Never),
            details: buffer
                .text(&buffer.start_iter(), &buffer.end_iter(), false)
                .to_string(),
            show_as: SHOW_AS[show_as_row.selected() as usize % SHOW_AS.len()],
            people: invited.borrow().clone(),
        };
        let draft = match &edit {
            Some(edit) => edit.edited(values, &Local),
            None => calendar::draft_from_form(values, &Local),
        };
        let draft = match draft {
            Ok(draft) => draft,
            Err(problem) => {
                error.set_title(&problem);
                error.set_revealed(true);
                return;
            }
        };
        error.set_revealed(false);
        // Nothing changes while it is saved, and it cannot go out twice.
        let form = [
            page.upcast_ref::<gtk::Widget>(),
            cancel.upcast_ref(),
            send.upcast_ref(),
        ];
        let form = form.map(|part| part.clone());
        form.iter().for_each(|part| part.set_sensitive(false));
        let (dialog, error) = (dialog.clone(), error.clone());
        let edit = edit.clone();
        glib::spawn_future_local(async move {
            let backend = &ui.context.backend;
            let saved = match &edit {
                Some(edit) => backend.update_meeting(edit, draft).await,
                None => backend.create_meeting(draft).await.map(|_| ()),
            };
            match saved {
                Ok(()) => {
                    if let Some(dialog) = dialog.upgrade() {
                        dialog.close();
                    }
                    ui.changed();
                }
                Err(problem) => {
                    log::warn!("meeting not saved");
                    if !dialog.upgrade().is_some_and(|dialog| dialog.is_mapped()) {
                        // Closed with Escape while it was saved.
                        ui.notice(&tr!("Meeting not saved: {error}", error = problem));
                        return;
                    }
                    error.set_title(&problem);
                    error.set_revealed(true);
                    form.iter().for_each(|part| part.set_sensitive(true));
                }
            }
        });
    });
    if editing {
        // Not the title: the focus selects it, and the first key would replace it.
        shown_dialog.set_focus(Some(&focus_cancel));
    } else {
        shown_dialog.set_focus(Some(&focus_title));
    }
    shown_dialog.present(Some(&ui.content));
}

pub(crate) fn select(picker: &gtk::Calendar, date: NaiveDate) {
    if let Ok(day) = glib::DateTime::from_local(
        date.year(),
        date.month() as i32,
        date.day() as i32,
        0,
        0,
        0.0,
    ) {
        picker.select_day(&day);
    }
}

fn by_address(address: String) -> Invitee {
    Invitee {
        user_id: None,
        name: address.clone(),
        mail: Some(address),
    }
}

fn is_address(text: &str) -> bool {
    let Some((name, domain)) = text.split_once('@') else {
        return false;
    };
    !name.is_empty() && domain.contains('.') && !text.contains(char::is_whitespace)
}
