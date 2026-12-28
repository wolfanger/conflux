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
        let labels: Vec<String> = entries
            .iter()
            .map(|entry| crate::calls::device_label(&entry.label))
            .collect();
        let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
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
/// never replaces a newer one. The watch rests while its window is hidden (the app running in
/// the background) and ends when the row leaves its window or that window is closed: a closed
/// window leaves the application, and it may live on while a closure still holds it.
pub(crate) fn watch_cameras<F, Fut>(row: &adw::ComboRow, reload: F)
where
    F: Fn() -> Fut + 'static,
    Fut: std::future::Future<Output = ()> + 'static,
{
    let Some(mut hotplug) = CameraHotplug::new() else {
        return;
    };
    let row = row.downgrade();
    let watch = move || camera_watch(row.upgrade().and_then(|row| row.root()));
    glib::spawn_future_local(async move {
        loop {
            glib::timeout_future(CAMERA_WATCH_PERIOD).await;
            match watch() {
                CameraWatch::End => return,
                CameraWatch::Rest => continue,
                CameraWatch::Look => {}
            }
            if !hotplug.poll() {
                continue;
            }
            // Another change while settling starts the waits again.
            let mut step = 0;
            while let Some(wait) = CAMERA_SETTLE.get(step) {
                glib::timeout_future(*wait).await;
                match watch() {
                    CameraWatch::End => return,
                    CameraWatch::Rest => break,
                    CameraWatch::Look => {}
                }
                step = if hotplug.poll() { 0 } else { step + 1 };
                reload().await;
            }
        }
    });
}

#[derive(Debug, PartialEq, Eq)]
enum CameraWatch {
    /// The window shows: look at the camera nodes.
    Look,
    /// The window is hidden but still the app's: look again once it shows.
    Rest,
    /// The row left its window, or the window was closed.
    End,
}

fn camera_watch(root: Option<gtk::Root>) -> CameraWatch {
    let Some(root) = root else {
        return CameraWatch::End;
    };
    match root.downcast::<gtk::Window>() {
        // A closed window is no longer the application's.
        Ok(window) if window.application().is_none() => CameraWatch::End,
        Ok(window) if !window.is_visible() => CameraWatch::Rest,
        _ => CameraWatch::Look,
    }
}
