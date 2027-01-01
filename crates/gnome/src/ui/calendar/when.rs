//! Date, Start and End, as the meeting form and Propose New Time have them.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use chrono::{Duration, NaiveDate, NaiveDateTime, NaiveTime};

use super::new_meeting::{picked_day, select};
use crate::calendar;
use crate::format::{self, Clock};
use crate::i18n::gettext;

type Listeners = Rc<RefCell<Vec<Rc<dyn Fn()>>>>;

pub(super) struct When {
    date_row: adw::ActionRow,
    start_row: adw::ComboRow,
    end_row: adw::ComboRow,
    date: Rc<Cell<NaiveDate>>,
    times: Rc<Vec<NaiveTime>>,
    end_times: Rc<RefCell<Vec<NaiveTime>>>,
    changed: Listeners,
}

impl When {
    pub fn new(start: NaiveDateTime, end: NaiveTime) -> When {
        let mut times = calendar::time_choices();
        // A meeting can start off the half hour.
        if let Err(place) = times.binary_search(&start.time()) {
            times.insert(place, start.time());
        }
        let times = Rc::new(times);
        let changed: Listeners = Rc::default();
        let date = Rc::new(Cell::new(start.date()));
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
        let clock = Clock::current();
        let labels: Vec<String> = times.iter().map(|time| clock.time(*time)).collect();
        let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
        let selected = times.iter().position(|time| *time == start.time());
        let start_row = adw::ComboRow::builder()
            .title(gettext("Start"))
            .model(&gtk::StringList::new(&labels))
            .selected(selected.unwrap_or(0) as u32)
            .build();
        let end_model = gtk::StringList::new(&[]);
        let end_row = adw::ComboRow::builder()
            .title(gettext("End"))
            .model(&end_model)
            .build();

        // The End list counts from the start: "10:30 (30 min)"; a new start keeps the length.
        let end_times: Rc<RefCell<Vec<NaiveTime>>> = Rc::default();
        let fill_end = {
            let (end_times, end_row) = (end_times.clone(), end_row.clone());
            move |start: NaiveTime, end: NaiveTime| {
                let after = calendar::end_choices(start, end);
                let labels: Vec<String> = after
                    .iter()
                    .map(|time| calendar::end_choice_label(start, *time, clock))
                    .collect();
                let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
                let selected = after.iter().position(|time| *time == end).unwrap_or(0) as u32;
                // First: the selection tells whoever listens, and they read these.
                *end_times.borrow_mut() = after;
                end_model.splice(0, end_model.n_items(), &refs);
                end_row.set_selected(selected);
            }
        };
        fill_end(start.time(), end);
        {
            let (times, end_times, end_row) = (times.clone(), end_times.clone(), end_row.clone());
            let (last_start, changed) = (Cell::new(start.time()), changed.clone());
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
                tell(&changed);
            });
        }
        {
            let changed = changed.clone();
            end_row.connect_selected_notify(move |_| tell(&changed));
        }
        {
            let (date, changed, button) = (date.clone(), changed.clone(), date_button.downgrade());
            picker.connect_day_selected(move |picker| {
                if let Some(day) = picked_day(picker) {
                    date.set(day);
                    date_label.set_label(&format::day_with_year(day));
                    tell(&changed);
                    if let Some(button) = button.upgrade() {
                        button.popdown();
                    }
                }
            });
        }
        When {
            date_row,
            start_row,
            end_row,
            date,
            times,
            end_times,
            changed,
        }
    }

    fn rows(&self) -> [&gtk::Widget; 3] {
        [
            self.date_row.upcast_ref(),
            self.start_row.upcast_ref(),
            self.end_row.upcast_ref(),
        ]
    }

    pub fn add_to(&self, group: &adw::PreferencesGroup) {
        self.rows().into_iter().for_each(|row| group.add(row));
    }

    pub fn set_visible(&self, visible: bool) {
        self.rows()
            .into_iter()
            .for_each(|row| row.set_visible(visible));
    }

    /// Runs after another date, start or end was picked.
    pub fn connect_changed(&self, listener: Rc<dyn Fn()>) {
        self.changed.borrow_mut().push(listener);
    }

    pub fn date(&self) -> Rc<Cell<NaiveDate>> {
        self.date.clone()
    }

    /// The day, the start and the end; an end at or before the start is on the next day.
    pub fn picked(&self) -> Option<(NaiveDate, NaiveTime, NaiveTime)> {
        let start = self
            .times
            .get(self.start_row.selected() as usize)
            .copied()?;
        let ends = self.end_times.borrow();
        let end = ends.get(self.end_row.selected() as usize).copied()?;
        Some((self.date.get(), start, end))
    }
}

fn tell(listeners: &Listeners) {
    let listeners = listeners.borrow().clone();
    listeners.iter().for_each(|listener| listener());
}
