//! Settings, laid out like Teams' own: General, Notifications and activity, Devices. Texts are
//! Teams' where Teams has the setting. Everything saves as soon as it changes.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use calling::{DeviceChoice, MicSettings};
use gtk::glib;

use super::Ctx;
use super::call::CallUi;
use super::device_row::DeviceRow;
use crate::backend::Command;
use crate::calls::effects;
use crate::settings::{self, ChannelPostOrder, Settings};

const MUSIC_MODE_NOTE: &str = "Off while music mode is on";
const NOISE_DETAIL: &str = "Removes background noise from your microphone";
/// Rusty Teams' Settings › Chats › Channel posts, in the order of its choices.
const CHANNEL_POST_ORDERS: [(&str, ChannelPostOrder); 2] = [
    ("Newest Activity First", ChannelPostOrder::NewestFirst),
    ("Oldest First", ChannelPostOrder::OldestFirst),
];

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
    page: Option<&str>,
    on_change: impl Fn() + 'static,
) {
    let dialog = adw::PreferencesDialog::builder()
        .title("Preferences")
        .search_enabled(true)
        .build();
    // A personal account has no channels and no calls here: nothing for them shows.
    let capabilities = context.backend.capabilities();
    dialog.add(&general_page(&context, &settings, Rc::new(on_change)));
    dialog.add(&notifications_page(&settings, capabilities));
    if capabilities.calls {
        dialog.add(&devices_page(&context, &calls));
    }
    if let Some(page) = page {
        dialog.set_visible_page_name(page);
    }
    dialog.present(Some(parent));
}

fn general_page(
    context: &Ctx,
    settings: &Rc<RefCell<Settings>>,
    on_change: Rc<dyn Fn()>,
) -> adw::PreferencesPage {
    let current = settings.borrow().clone();
    let autostart = switch_row(
        &format!("Auto-Start {}", crate::APP_NAME),
        None,
        current.autostart,
    );
    let background = switch_row(
        "Open Application in Background",
        None,
        current.open_in_background,
    );
    background.set_sensitive(current.autostart);
    // With a tray icon this is Rusty Teams' "close to tray" (`close_to_tray_detail`).
    let keep_running = switch_row(
        "On Close, Keep the Application Running",
        Some(if crate::tray::available() {
            "Closing the window hides it to the tray"
        } else if context.backend.capabilities().calls {
            "Closing the window keeps chats and calls coming in"
        } else {
            "Closing the window keeps chats coming in"
        }),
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

    let post_order = adw::ComboRow::builder()
        .title("Channel Posts")
        .subtitle("Order of posts in a channel's Posts feed")
        .model(&gtk::StringList::new(
            &CHANNEL_POST_ORDERS.map(|(label, _)| label),
        ))
        .selected(
            CHANNEL_POST_ORDERS
                .iter()
                .position(|(_, order)| *order == current.channel_post_order)
                .unwrap_or(0) as u32,
        )
        .build();
    {
        let (settings, save) = (settings.clone(), save.clone());
        post_order.connect_selected_notify(move |row| {
            let Some((_, order)) = CHANNEL_POST_ORDERS.get(row.selected() as usize) else {
                return;
            };
            settings.borrow_mut().channel_post_order = *order;
            save();
        });
    }
    // Rusty Teams' Settings › Chats › Read receipts: a Teams setting, kept in the account.
    let read_receipts = switch_row(
        "Read Receipts",
        Some("Let people know when you've seen their messages and know when they've seen yours"),
        teams_core::stored_chat_settings(&context.backend.store)
            .settings()
            .read_receipts,
    );
    {
        let backend = context.backend.clone();
        read_receipts.connect_active_notify(move |row| {
            backend.send(Command::SetReadReceipts(row.is_active()))
        });
    }
    let chats = adw::PreferencesGroup::builder()
        .title("Chats and Channels")
        .build();
    chats.add(&read_receipts);
    chats.add(&post_order);
    chats.set_visible(context.backend.capabilities().teams_and_channels);
    page.add(&chats);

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

fn notifications_page(
    settings: &Rc<RefCell<Settings>>,
    capabilities: crate::account::Capabilities,
) -> adw::PreferencesPage {
    let notifications = switch_row(
        "Desktop Notifications",
        Some(if capabilities.calls {
            "New chat messages and @mentions in channels. Incoming calls always ring."
        } else {
            "New chat messages."
        }),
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
        .title(if capabilities.activity {
            "Notifications and Activity"
        } else {
            "Notifications"
        })
        .build();
    group.add(&notifications);
    let page = adw::PreferencesPage::builder()
        .title("Notifications")
        .name("notifications")
        .icon_name("preferences-system-notifications-symbolic")
        .build();
    page.add(&group);
    page
}

/// Settings › Devices' camera rows in Rusty Teams (`crates/app/src/settings/devices.rs`):
/// Background, then Mirror my video, Auto framing, Adjust brightness and Soft focus, with the
/// soft focus strength while it is on.
fn effect_rows(calls: &Rc<CallUi>) -> Vec<gtk::Widget> {
    let background = adw::ActionRow::builder()
        .title("Background")
        .activatable(true)
        .build();
    background.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
    let name = {
        let calls = Rc::downgrade(calls);
        move || {
            calls.upgrade().map(|calls| {
                let look = calls.look();
                look.library.name(&look.pick)
            })
        }
    };
    background.set_subtitle(&name().unwrap_or_default());
    {
        let calls = calls.clone();
        background.connect_activated(move |row| calls.show_backgrounds(row));
    }
    {
        let row = background.downgrade();
        calls.watch_look(move || {
            let (Some(row), Some(text)) = (row.upgrade(), name()) else {
                return false;
            };
            row.set_subtitle(&text);
            true
        });
    }
    let effects = calls.look().effects;
    let mirror = switch_row(
        "Mirror My Video",
        Some("Only in your own view; others see you as you are"),
        effects.mirror,
    );
    let framing = switch_row("Auto Framing", None, effects.auto_framing);
    let brightness = switch_row("Adjust Brightness", None, effects.adjust_brightness);
    let soft_focus = switch_row("Soft Focus", None, effects.soft_focus);
    let levels = gtk::StringList::new(&effects::SOFT_FOCUS_LEVELS.map(|(label, _)| label));
    let strength = adw::ComboRow::builder()
        .title("Soft Focus Strength")
        .model(&levels)
        .selected(effects::soft_focus_level(effects.soft_focus_strength) as u32)
        .visible(effects.soft_focus)
        .build();
    let save = {
        let calls = calls.clone();
        let (mirror, framing, brightness, soft_focus, strength) = (
            mirror.clone(),
            framing.clone(),
            brightness.clone(),
            soft_focus.clone(),
            strength.clone(),
        );
        Rc::new(move || {
            strength.set_visible(soft_focus.is_active());
            let level = effects::SOFT_FOCUS_LEVELS
                .get(strength.selected() as usize)
                .map_or(calling::effects::SOFT_FOCUS_DEFAULT, |(_, level)| *level);
            calls.set_effects(calling::CameraEffects {
                mirror: mirror.is_active(),
                auto_framing: framing.is_active(),
                adjust_brightness: brightness.is_active(),
                soft_focus: soft_focus.is_active(),
                soft_focus_strength: level,
            });
        })
    };
    for row in [&mirror, &framing, &brightness, &soft_focus] {
        let save = save.clone();
        row.connect_active_notify(move |_| save());
    }
    strength.connect_selected_notify(move |_| save());
    vec![
        background.upcast(),
        mirror.upcast(),
        framing.upcast(),
        brightness.upcast(),
        soft_focus.upcast(),
        strength.upcast(),
    ]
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
        .title("Make a Test Call")
        .start_icon_name("call-start-symbolic")
        .build();
    {
        let calls = calls.clone();
        test_call.connect_activated(move |_| calls.test_call());
    }
    let audio = adw::PreferencesGroup::builder()
        .title("Audio Devices")
        .build();
    audio.add(&speaker.row);
    audio.add(&microphone.row);
    audio.add(&test_call);

    let mic = calls.mic();
    let noise = switch_row(
        "Noise Suppression",
        Some(NOISE_DETAIL),
        mic.noise_suppression,
    );
    let gain = switch_row("Automatically Adjust Mic Sensitivity", None, mic.auto_gain);
    let music = switch_row("Music Mode", None, mic.music_mode);
    let processing = adw::PreferencesGroup::builder()
        .title("Audio Settings")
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
    let test = Rc::new(calls.camera_test());
    let camera = {
        let (calls, test) = (calls.clone(), test.clone());
        DeviceRow::new("Camera", move |choice| {
            calls.set_camera(choice);
            test.restart();
        })
    };
    camera.fill(
        calling::camera::camera_entries(&[]),
        &DeviceChoice::SystemDefault,
    );
    let video = adw::PreferencesGroup::builder().title("Video").build();
    video.add(&camera.row);
    for row in effect_rows(calls) {
        video.add(&row);
    }
    video.add(&test.widget);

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
