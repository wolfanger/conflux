//! A device dropdown shared by Settings and the pre-join screen.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use calling::camera::{CAMERA_SETTLE, CAMERA_WATCH_PERIOD, CameraHotplug};
use calling::{DeviceChoice, DeviceEntry};
use gtk::glib;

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

/// Reads the cameras again when one is plugged in or out while `row` is in a window, as Rusty
/// Teams' pre-join screen and Settings do (#1430): the camera nodes are looked at every two
/// seconds, and after a change `reload` runs after each of the settle waits, as a USB camera
/// shows up before udev has set it up. Each reload finishes before the next, so an older list
/// never replaces a newer one. The watch ends when the row leaves its window or that window
/// closes: a closed window is hidden, and it may live on while a closure still holds it.
pub(crate) fn watch_cameras<F, Fut>(row: &adw::ComboRow, reload: F)
where
    F: Fn() -> Fut + 'static,
    Fut: std::future::Future<Output = ()> + 'static,
{
    let Some(mut hotplug) = CameraHotplug::new() else {
        return;
    };
    let row = row.downgrade();
    let shown = move || {
        row.upgrade()
            .and_then(|row| row.root())
            .and_then(|root| root.downcast::<gtk::Window>().ok())
            .is_some_and(|window| window.is_visible())
    };
    glib::spawn_future_local(async move {
        loop {
            glib::timeout_future(CAMERA_WATCH_PERIOD).await;
            if !shown() {
                return;
            }
            if !hotplug.poll() {
                continue;
            }
            // Another change while settling starts the waits again.
            let mut step = 0;
            while let Some(wait) = CAMERA_SETTLE.get(step) {
                glib::timeout_future(*wait).await;
                if !shown() {
                    return;
                }
                step = if hotplug.poll() { 0 } else { step + 1 };
                reload().await;
            }
        }
    });
}
