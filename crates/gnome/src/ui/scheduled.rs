//! Schedule Send: asks when, and the list of what waits, after Rusty Teams' composer schedule menu
//! and its scheduled messages.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use chrono::{DateTime, Days, Local, NaiveDate, NaiveTime, TimeZone, Timelike, Utc};
use gtk::glib;

use super::Ctx;
use crate::backend::{Change, Scheduled};
use crate::calendar;
use crate::format::{self, Clock};
use crate::i18n::{gettext, trn};

/// The next full half hour, at least a quarter of an hour from now.
fn proposal(now: chrono::NaiveDateTime) -> (NaiveDate, usize) {
    let at = now + chrono::Duration::minutes(15);
    let slot = (at.hour() * 2 + at.minute() / 30 + 1) as usize;
    match slot {
        48.. => (at.date() + Days::new(1), 0),
        slot => (at.date(), slot),
    }
}

fn at_local(day: NaiveDate, time: NaiveTime) -> Option<DateTime<Utc>> {
    let at = Local.from_local_datetime(&day.and_time(time)).earliest()?;
    Some(at.with_timezone(&Utc))
}

/// Day and time; `done` gets `None` when the time passed while the dialog was open. `action` is the button.
pub fn ask(
    parent: &impl IsA<gtk::Widget>,
    title: &str,
    body: &str,
    action: &str,
    done: impl Fn(Option<DateTime<Utc>>) + 'static,
) {
    let (first, slot) = proposal(Local::now().naive_local());
    let times = calendar::time_choices();
    let clock = Clock::current();
    let labels: Vec<String> = times.iter().map(|time| clock.time(*time)).collect();
    let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
    let day = Rc::new(RefCell::new(first));
    let picker = gtk::Calendar::new();
    super::calendar::select_day(&picker, first);
    let time = adw::ComboRow::builder()
        .title(gettext("Time"))
        .model(&gtk::StringList::new(&labels))
        .selected(slot as u32)
        .build();
    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build();
    list.append(&time);
    let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
    content.append(&picker);
    content.append(&list);
    let alert = adw::AlertDialog::new(Some(title), Some(body));
    alert.set_extra_child(Some(&content));
    alert.add_responses(&[("cancel", &gettext("Cancel")), ("schedule", action)]);
    alert.set_response_appearance("schedule", adw::ResponseAppearance::Suggested);
    alert.set_default_response(Some("schedule"));
    alert.set_close_response("cancel");
    let picked = {
        let (day, time) = (day.clone(), time.downgrade());
        move || {
            let slot = time.upgrade()?.selected() as usize;
            at_local(*day.borrow(), *times.get(slot)?).filter(|at| *at > Utc::now())
        }
    };
    let check: Rc<dyn Fn()> = {
        let (alert, picked) = (alert.downgrade(), picked.clone());
        Rc::new(move || {
            if let Some(alert) = alert.upgrade() {
                alert.set_response_enabled("schedule", picked().is_some());
            }
        })
    };
    {
        let check = check.clone();
        picker.connect_day_selected(move |picker| {
            let date = picker.date();
            if let Some(date) = NaiveDate::from_ymd_opt(
                date.year(),
                date.month() as u32,
                date.day_of_month() as u32,
            ) {
                *day.borrow_mut() = date;
            }
            check();
        });
    }
    time.connect_selected_notify(move |_| check());
    alert.connect_response(Some("schedule"), move |_, _| {
        done(picked());
    });
    alert.present(Some(parent));
}

/// "2 scheduled messages" above the message box.
pub fn count_label(count: usize) -> String {
    trn!(
        "{count} scheduled message",
        "{count} scheduled messages",
        count,
        count = count,
    )
}

/// What waits in the conversation, each to send now or to delete. `changed` runs after a change.
pub fn show(
    context: &Ctx,
    parent: &impl IsA<gtk::Widget>,
    waiting: &[Scheduled],
    changed: impl Fn(Result<Change, String>) + 'static,
) {
    let group = adw::PreferencesGroup::new();
    let page = adw::PreferencesPage::new();
    page.add(&group);
    let view = adw::ToolbarView::builder().content(&page).build();
    view.add_top_bar(&adw::HeaderBar::new());
    let dialog = adw::Dialog::builder()
        .title(gettext("Scheduled Messages"))
        .content_width(460)
        .content_height(360)
        .child(&view)
        .build();
    let changed: Rc<dyn Fn(Result<Change, String>)> = Rc::new(changed);
    for message in waiting {
        let row = adw::ActionRow::builder()
            .title(format::one_line(&message.body.plain_text()))
            .subtitle(when(message, Clock::current()))
            .use_markup(false)
            .title_lines(2)
            .build();
        for (icon, label, sends) in [
            (
                format!("{}-send-symbolic", crate::APP_ID),
                gettext("Send Now"),
                true,
            ),
            ("user-trash-symbolic".to_owned(), gettext("Delete"), false),
        ] {
            let button = gtk::Button::builder()
                .icon_name(icon)
                .tooltip_text(label)
                .valign(gtk::Align::Center)
                .css_classes(["flat"])
                .build();
            let (context, message, changed) = (context.clone(), message.clone(), changed.clone());
            let (dialog, line) = (dialog.downgrade(), row.downgrade());
            button.connect_clicked(move |_| {
                // Once only: a second click would send it twice, or delete what is being sent.
                if let Some(line) = line.upgrade() {
                    line.set_sensitive(false);
                }
                let (context, message) = (context.clone(), message.clone());
                let (changed, dialog) = (changed.clone(), dialog.clone());
                glib::spawn_future_local(async move {
                    let outcome = if sends {
                        context.backend.send_scheduled_now(&message).await
                    } else {
                        context.backend.cancel_scheduled(&message).await
                    };
                    if let Some(dialog) = dialog.upgrade() {
                        dialog.close();
                    }
                    changed(outcome);
                });
            });
            row.add_suffix(&button);
        }
        group.add(&row);
    }
    dialog.present(Some(parent));
}

fn when(message: &Scheduled, clock: Clock) -> String {
    if message.failed {
        return gettext("Couldn't send at the scheduled time.");
    }
    crate::reminders::when(message.send_at, clock)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_proposal_is_a_coming_half_hour() {
        let day = NaiveDate::from_ymd_opt(2026, 12, 31).unwrap();
        let at = |hour, minute| day.and_hms_opt(hour, minute, 0).unwrap();
        assert_eq!(proposal(at(9, 0)), (day, 19));
        assert_eq!(proposal(at(9, 20)), (day, 20));
        assert_eq!(proposal(at(23, 40)), (day + Days::new(1), 0));
    }
}
