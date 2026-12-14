//! Settings, laid out like Teams' own: General, Notifications and activity, Devices. Texts are
//! Teams' where Teams has the setting. Everything saves as soon as it changes.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use calling::{DeviceChoice, DeviceEntry, MicSettings};
use gtk::glib;

use super::Ctx;
use super::call::CallUi;
use crate::backend::Command;
use crate::settings::{self, Settings};

const MUSIC_MODE_NOTE: &str = "Off while music mode is on";
const NOISE_DETAIL: &str = "Removes background noise from your microphone";

fn switch_row(title: &str, subtitle: Option<&str>, active: bool) -> adw::SwitchRow {
    let row = adw::SwitchRow::builder()
        .title(title)
        .active(active)
        .build();
    if let Some(subtitle) = subtitle {
        row.set_subtitle(subtitle);
    }
    row
}

pub fn show(
    parent: &impl IsA<gtk::Widget>,
    context: Ctx,
    calls: Rc<CallUi>,
    settings: Rc<RefCell<Settings>>,
    on_change: impl Fn() + 'static,
) {
    let dialog = adw::PreferencesDialog::builder()
        .title("Settings")
        .search_enabled(true)
        .build();
    dialog.add(&general_page(&context, &settings, Rc::new(on_change)));
    dialog.add(&notifications_page(&settings));
    dialog.add(&devices_page(&context, &calls));
    dialog.present(Some(parent));
}

fn general_page(
    context: &Ctx,
    settings: &Rc<RefCell<Settings>>,
    on_change: Rc<dyn Fn()>,
) -> adw::PreferencesPage {
    let current = settings.borrow().clone();
    let autostart = switch_row(
        &format!("Auto-start {}", crate::APP_NAME),
        None,
        current.autostart,
    );
    let background = switch_row(
        "Open application in background",
        None,
        current.open_in_background,
    );
    background.set_sensitive(current.autostart);
    let keep_running = switch_row(
        "On close, keep the application running",
        Some("Closing the window keeps chats and calls coming in"),
        current.run_in_background,
    );
    let application = adw::PreferencesGroup::builder()
        .title("Application")
        .build();
    application.add(&autostart);
    application.add(&background);
    application.add(&keep_running);
    let page = adw::PreferencesPage::builder()
        .title("General")
        .icon_name("preferences-system-symbolic")
        .build();
    page.add(&application);

    let save = {
        let settings = settings.clone();
        let (autostart, background, keep_running) =
            (autostart.clone(), background.clone(), keep_running.clone());
        move || {
            let mut new = settings.borrow().clone();
            new.autostart = autostart.is_active();
            new.open_in_background = background.is_active();
            new.run_in_background = keep_running.is_active();
            background.set_sensitive(new.autostart);
            let old = settings.replace(new.clone());
            if (old.autostart, old.open_in_background) != (new.autostart, new.open_in_background) {
                settings::apply_autostart(new.autostart, new.open_in_background);
            }
            new.save();
            on_change();
        }
    };
    let save = Rc::new(save);
    for row in [&autostart, &background, &keep_running] {
        let save = save.clone();
        row.connect_active_notify(move |_| save());
    }

    if !context.backend.demo {
        let sign_in = adw::ButtonRow::builder()
            .title("Show Sign-In Window")
            .build();
        let backend = context.backend.clone();
        sign_in.connect_activated(move |_| backend.send(Command::ShowSignIn));
        let account = adw::PreferencesGroup::builder()
            .title("Account")
            .description("Teams runs in a separate browser profile in the background. Its window opens when Microsoft asks you to sign in.")
            .build();
        account.add(&sign_in);
        page.add(&account);
    }
    page
}

fn notifications_page(settings: &Rc<RefCell<Settings>>) -> adw::PreferencesPage {
    let notifications = switch_row(
        "Desktop notifications",
        Some("New chat messages and @mentions in channels. Incoming calls always ring."),
        settings.borrow().notifications,
    );
    let settings = settings.clone();
    notifications.connect_active_notify(move |row| {
        let mut new = settings.borrow().clone();
        new.notifications = row.is_active();
        new.save();
        settings.replace(new);
    });
    let group = adw::PreferencesGroup::builder()
        .title("Notifications and activity")
        .build();
    group.add(&notifications);
    let page = adw::PreferencesPage::builder()
        .title("Notifications")
        .icon_name("preferences-system-notifications-symbolic")
        .build();
    page.add(&group);
    page
}

/// A device dropdown: the entries behind its labels and a guard against its own updates. The
/// selection handler owns both, so it keeps working however long the dialog stays open.
#[derive(Clone)]
struct DeviceRow {
    row: adw::ComboRow,
    entries: Rc<RefCell<Vec<DeviceEntry>>>,
    filling: Rc<Cell<bool>>,
}

impl DeviceRow {
    fn new(title: &str, pick: impl Fn(DeviceChoice) + 'static) -> DeviceRow {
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

    fn fill(&self, entries: Vec<DeviceEntry>, selected: &DeviceChoice) {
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

fn devices_page(context: &Ctx, calls: &Rc<CallUi>) -> adw::PreferencesPage {
    let speaker = {
        let calls = calls.clone();
        DeviceRow::new("Speaker", move |choice| calls.set_output(choice))
    };
    let microphone = {
        let calls = calls.clone();
        DeviceRow::new("Microphone", move |choice| calls.set_input(choice))
    };
    let empty = calling::DeviceLists::default();
    speaker.fill(empty.output_entries(), &DeviceChoice::SystemDefault);
    microphone.fill(empty.input_entries(), &DeviceChoice::SystemDefault);
    let test_call = adw::ButtonRow::builder()
        .title("Make a test call")
        .start_icon_name("call-start-symbolic")
        .build();
    {
        let calls = calls.clone();
        test_call.connect_activated(move |_| calls.test_call());
    }
    let audio = adw::PreferencesGroup::builder()
        .title("Audio devices")
        .build();
    audio.add(&speaker.row);
    audio.add(&microphone.row);
    audio.add(&test_call);

    let mic = calls.mic();
    let noise = switch_row(
        "Noise suppression",
        Some(NOISE_DETAIL),
        mic.noise_suppression,
    );
    let gain = switch_row("Automatically adjust mic sensitivity", None, mic.auto_gain);
    let music = switch_row("Music mode", None, mic.music_mode);
    let processing = adw::PreferencesGroup::builder()
        .title("Audio settings")
        .build();
    processing.add(&noise);
    processing.add(&gain);
    processing.add(&music);
    let sync_music = {
        let noise = noise.clone();
        move |music_mode: bool| {
            noise.set_sensitive(!music_mode);
            noise.set_subtitle(if music_mode {
                MUSIC_MODE_NOTE
            } else {
                NOISE_DETAIL
            });
        }
    };
    sync_music(mic.music_mode);
    let save = {
        let calls = calls.clone();
        let (noise, gain, music) = (noise.clone(), gain.clone(), music.clone());
        move || {
            sync_music(music.is_active());
            calls.set_mic(MicSettings {
                noise_suppression: noise.is_active(),
                auto_gain: gain.is_active(),
                music_mode: music.is_active(),
                ..calls.mic()
            });
        }
    };
    let save = Rc::new(save);
    for row in [&noise, &gain, &music] {
        let save = save.clone();
        row.connect_active_notify(move |_| save());
    }

    let page = adw::PreferencesPage::builder()
        .title("Devices")
        .icon_name("audio-headphones-symbolic")
        .build();
    let camera = {
        let calls = calls.clone();
        DeviceRow::new("Camera", move |choice| calls.set_camera(choice))
    };
    camera.fill(
        calling::camera::camera_entries(&[]),
        &DeviceChoice::SystemDefault,
    );
    let video = adw::PreferencesGroup::builder().title("Video").build();
    video.add(&camera.row);

    page.add(&audio);
    page.add(&processing);
    page.add(&video);

    let service = context.backend.calls.clone();
    let calls = calls.clone();
    glib::spawn_future_local(async move {
        let lists = service.devices().await;
        speaker.fill(lists.output_entries(), &calls.output());
        microphone.fill(lists.input_entries(), &calls.input());
        let cameras = service.cameras().await;
        camera.fill(calling::camera::camera_entries(&cameras), &calls.camera());
    });
    page
}
