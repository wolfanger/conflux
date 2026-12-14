//! A device dropdown shared by Settings and the pre-join screen.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use calling::{DeviceChoice, DeviceEntry};

/// A device dropdown: the entries behind its labels and a guard against its own updates. The
/// selection handler owns both, so it keeps working however long the dialog stays open.
#[derive(Clone)]
pub(crate) struct DeviceRow {
    pub row: adw::ComboRow,
    entries: Rc<RefCell<Vec<DeviceEntry>>>,
    filling: Rc<Cell<bool>>,
}

impl DeviceRow {
    pub fn new(title: &str, pick: impl Fn(DeviceChoice) + 'static) -> DeviceRow {
        let this = DeviceRow {
            row: adw::ComboRow::builder().title(title).build(),
            entries: Rc::default(),
            filling: Rc::default(),
        };
        let (entries, filling) = (this.entries.clone(), this.filling.clone());
        this.row.connect_selected_notify(move |row| {
            if filling.get() {
                return;
            }
            let choice = entries
                .borrow()
                .get(row.selected() as usize)
                .map(|entry| entry.choice.clone());
            if let Some(choice) = choice {
                pick(choice);
            }
        });
        this
    }

    pub fn fill(&self, entries: Vec<DeviceEntry>, selected: &DeviceChoice) {
        self.filling.set(true);
        let labels: Vec<&str> = entries.iter().map(|entry| entry.label.as_str()).collect();
        self.row.set_model(Some(&gtk::StringList::new(&labels)));
        let index = entries
            .iter()
            .position(|entry| entry.choice == *selected)
            .unwrap_or(0);
        self.row.set_selected(index as u32);
        *self.entries.borrow_mut() = entries;
        self.filling.set(false);
    }
}
