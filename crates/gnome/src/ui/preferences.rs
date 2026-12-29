//! Settings, laid out like Teams' own: General with the notifications, and Devices. Texts are
//! Teams' where Teams has the setting. Everything saves as soon as it changes.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use calling::{DeviceChoice, MicSettings};
use gtk::glib;

use super::Ctx;
use super::call::CallUi;
use super::device_row::DeviceRow;
use crate::backend::Command;
use crate::calls::effects;
use crate::i18n::{gettext, gettext_noop, tr};
use crate::settings::{self, ChannelPostOrder, Settings};

fn music_mode_note() -> String {
    gettext("Off while music mode is on")
}

fn noise_detail() -> String {
    gettext("Removes background noise from your microphone")
}

/// A value of more characters may be cut in a narrow window, down to `LONG_VALUE_MIN`.
const LONG_VALUE: usize = 24;
const LONG_VALUE_MIN: i32 = 12;

/// Rusty Teams' Settings › Chats › Channel posts, in the order of its choices.
const CHANNEL_POST_ORDERS: [(&str, ChannelPostOrder); 2] = [
    (
        gettext_noop("Newest Activity First"),
        ChannelPostOrder::NewestFirst,
    ),
    (gettext_noop("Oldest First"), ChannelPostOrder::OldestFirst),
];

/// Teams' Read receipts setting as Preferences saves it, after Rusty Teams' `save_chat_setting`:
/// the switch shows the choice at once, and a failed save puts back the value before it. One save
/// runs at a time and the newest choice goes last, so replies cannot arrive out of order. The
/// cache keeps what Teams has: the backend stores the setting only once Teams took it.
#[derive(Default)]
pub struct ReadReceipts {
    /// The newest choice while saves run.
    latest: Cell<Option<bool>>,
    /// The choice to send after the running save.
    next: Cell<Option<bool>>,
    /// The switches shown and their handlers, so they can be set back without saving.
    switches: RefCell<Vec<(glib::WeakRef<adw::SwitchRow>, glib::SignalHandlerId)>>,
}

impl ReadReceipts {
    fn stored(context: &Ctx) -> bool {
        teams_core::stored_chat_settings(&context.backend.store)
            .settings()
            .read_receipts
    }

    /// What a newly opened switch shows: the newest choice, or what Teams has.
    fn shown(&self, context: &Ctx) -> bool {
        self.latest.get().unwrap_or_else(|| Self::stored(context))
    }

    fn show_on(&self, switch: &adw::SwitchRow, handler: glib::SignalHandlerId) {
        let mut switches = self.switches.borrow_mut();
        switches.retain(|(switch, _)| switch.upgrade().is_some());
        switches.push((switch.downgrade(), handler));
    }

    /// The switches show `on` without saving it.
    fn show(&self, on: bool) {
        for (switch, handler) in self.switches.borrow().iter() {
            if let Some(switch) = switch.upgrade() {
                switch.block_signal(handler);
                switch.set_active(on);
                switch.unblock_signal(handler);
            }
        }
    }

    fn choose(context: &Ctx, on: bool) {
        let saves = &context.read_receipts;
        let running = saves.latest.replace(Some(on)).is_some();
        saves.next.set(Some(on));
        if running {
            return;
        }
        let context = context.clone();
        glib::spawn_future_local(async move {
            let saves = &context.read_receipts;
            while let Some(on) = saves.next.take() {
                if on == Self::stored(&context) {
                    continue;
                }
                let (saved, reply) = async_channel::bounded(1);
                context.backend.send(Command::SetReadReceipts { on, saved });
                if !reply.recv().await.unwrap_or(false) {
                    // Rolled back: later choices go with it, the toast says it failed.
                    saves.next.set(None);
                }
            }
            saves.latest.set(None);
            saves.show(Self::stored(&context));
        });
    }
}

/// The field of `CameraEffects` a switch of Preferences › Devices turns on and off.
type EffectField = fn(&mut calling::CameraEffects) -> &mut bool;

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
        .title(gettext("Preferences"))
        .search_enabled(true)
        .build();
    // A personal account has no channels and no calls here: nothing for them shows.
    let capabilities = context.backend.capabilities();
    dialog.add(&general_page(
        &dialog,
        &context,
        &settings,
        Rc::new(on_change),
    ));
    if capabilities.calls {
        dialog.add(&devices_page(&context, &calls));
    }
    dialog.present(Some(parent));
}

fn general_page(
    dialog: &adw::PreferencesDialog,
    context: &Ctx,
    settings: &Rc<RefCell<Settings>>,
    on_change: Rc<dyn Fn()>,
) -> adw::PreferencesPage {
    let current = settings.borrow().clone();
    let autostart = switch_row(
        &gettext("Start on Login"),
        Some(&tr!("Opens {app} when you log in", app = crate::APP_NAME)),
        current.autostart,
    );
    let background = switch_row(
        &gettext("Start in Background"),
        Some(&gettext("Starts at login without opening a window")),
        current.open_in_background,
    );
    background.set_sensitive(current.autostart);
    // With a tray icon this is Rusty Teams' "close to tray" (`close_to_tray_detail`).
    let keep_running = switch_row(
        &gettext("Run in Background"),
        Some(&if crate::tray::available() {
            gettext("Closing the window hides it to the tray")
        } else if context.backend.capabilities().calls {
            gettext("Closing the window keeps chats and calls coming in")
        } else {
            gettext("Closing the window keeps chats coming in")
        }),
        current.run_in_background,
    );
    let application = adw::PreferencesGroup::builder()
        .title(gettext("Application"))
        .build();
    application.add(&autostart);
    application.add(&background);
    application.add(&keep_running);
    let page = adw::PreferencesPage::builder()
        .title(gettext("General"))
        .icon_name("preferences-system-symbolic")
        .build();
    page.add(&application);
    page.add(&notifications_group(
        settings,
        context.backend.capabilities().calls,
    ));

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
        .title(gettext("Channel Posts"))
        .subtitle(gettext("Order of posts in a channel's Posts feed"))
        .model(&gtk::StringList::new(
            &CHANNEL_POST_ORDERS
                .map(|(label, _)| gettext(label))
                .each_ref()
                .map(String::as_str),
        ))
        .selected(
            CHANNEL_POST_ORDERS
                .iter()
                .position(|(_, order)| *order == current.channel_post_order)
                .unwrap_or(0) as u32,
        )
        .build();
    show_value_in_full(&post_order);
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
        &gettext("Read Receipts"),
        Some(
            gettext(
                "Let people know when you've seen their messages and know when they've seen yours",
            )
            .as_str(),
        ),
        context.read_receipts.shown(context),
    );
    {
        let weak = Rc::downgrade(context);
        let handler = read_receipts.connect_active_notify(move |row| {
            if let Some(context) = weak.upgrade() {
                ReadReceipts::choose(&context, row.is_active());
            }
        });
        context.read_receipts.show_on(&read_receipts, handler);
    }
    let chats = adw::PreferencesGroup::builder()
        .title(gettext("Chats and Channels"))
        .build();
    chats.add(&read_receipts);
    chats.add(&post_order);
    chats.set_visible(context.backend.capabilities().teams_and_channels);
    page.add(&chats);

    // Teams' Settings › General › Out of office: automatic replies, kept in the home mailbox.
    let schedule = adw::ActionRow::builder()
        .title(super::out_of_office::title())
        .subtitle(if context.guest_org {
            gettext(
                "Automatic replies are set in your home organization. Switch to it to change them.",
            )
        } else {
            gettext("Automatic replies, and Teams shows you as out of office")
        })
        .activatable(!context.guest_org)
        .sensitive(!context.guest_org)
        .build();
    if !context.guest_org {
        schedule.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
    }
    {
        let (context, dialog) = (context.clone(), dialog.downgrade());
        schedule.connect_activated(move |_| {
            let Some(dialog) = dialog.upgrade() else {
                return;
            };
            let toasts = dialog.downgrade();
            super::out_of_office::show(
                &dialog,
                &context,
                Rc::new(move |text: &str| {
                    if let Some(toasts) = toasts.upgrade() {
                        toasts
                            .add_toast(adw::Toast::builder().title(text).use_markup(false).build());
                    }
                }),
            );
        });
    }
    let out_of_office = adw::PreferencesGroup::builder()
        .title(gettext("Out of Office"))
        .build();
    out_of_office.add(&schedule);
    out_of_office.set_visible(context.backend.capabilities().own_status);
    page.add(&out_of_office);

    if !context.backend.demo {
        let sign_in = adw::ButtonRow::builder()
            .title(gettext("Show Sign-In Window"))
            .build();
        let backend = context.backend.clone();
        sign_in.connect_activated(move |_| backend.send(Command::ShowSignIn));
        let account = adw::PreferencesGroup::builder()
            .title(gettext("Account"))
            .description(gettext("Teams runs in a separate browser profile in the background. Its window opens when Microsoft asks you to sign in."))
            .build();
        account.add(&sign_in);
        page.add(&account);
    }
    page
}

/// The row's own value is not cut: in a narrow window the title and subtitle wrap instead. Only a
/// long device name still gives way. The list keeps the row's usual look with its check mark.
fn show_value_in_full(row: &adw::ComboRow) {
    row.set_list_factory(row.factory().as_ref());
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(|_, item| {
        if let Some(item) = item.downcast_ref::<gtk::ListItem>() {
            item.set_child(Some(&gtk::Label::new(None)));
        }
    });
    factory.connect_bind(|_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let text = item.item().and_downcast::<gtk::StringObject>();
        if let (Some(label), Some(text)) = (item.child().and_downcast::<gtk::Label>(), text) {
            let text = text.string();
            let long = text.chars().count() > LONG_VALUE;
            label.set_ellipsize(if long {
                gtk::pango::EllipsizeMode::End
            } else {
                gtk::pango::EllipsizeMode::None
            });
            label.set_width_chars(if long { LONG_VALUE_MIN } else { -1 });
            label.set_label(&text);
        }
    });
    row.set_factory(Some(&factory));
}

fn notifications_group(settings: &Rc<RefCell<Settings>>, calls: bool) -> adw::PreferencesGroup {
    let notifications = switch_row(
        &gettext("Desktop Notifications"),
        Some(&if calls {
            gettext("New chat messages and @mentions in channels. Incoming calls always ring.")
        } else {
            gettext("New chat messages")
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
        .title(gettext("Notifications"))
        .build();
    group.add(&notifications);
    group
}

/// Settings › Devices' camera rows in Rusty Teams (`crates/app/src/settings/devices.rs`):
/// Background, then Mirror my video, Auto framing, Adjust brightness and Soft focus, with the
/// soft focus strength while it is on.
fn effect_rows(calls: &Rc<CallUi>) -> Vec<gtk::Widget> {
    // The subtitle names the picture: a file name, not markup.
    let background = adw::ActionRow::builder()
        .title(gettext("Background"))
        .activatable(true)
        .use_markup(false)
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
    let effects = calls.look().effects;
    let mirror = switch_row(
        &gettext("Mirror My Video"),
        Some(gettext("Only in your own view; others see you as you are").as_str()),
        effects.mirror,
    );
    let framing = switch_row(&gettext("Auto Framing"), None, effects.auto_framing);
    let brightness = switch_row(
        &gettext("Adjust Brightness"),
        None,
        effects.adjust_brightness,
    );
    let soft_focus = switch_row(&gettext("Soft Focus"), None, effects.soft_focus);
    let levels = gtk::StringList::new(
        &effects::SOFT_FOCUS_LEVELS
            .map(|(label, _)| gettext(label))
            .each_ref()
            .map(String::as_str),
    );
    let strength = adw::ComboRow::builder()
        .title(gettext("Soft Focus Strength"))
        .model(&levels)
        .selected(effects::soft_focus_level(effects.soft_focus_strength) as u32)
        .visible(effects.soft_focus)
        .build();
    // Each switch changes only its own effect, so a change made elsewhere (the call's camera
    // menu, Turn Off Effects) is not undone by the next toggle here.
    let switches: [(&adw::SwitchRow, EffectField); 4] = [
        (&mirror, |effects| &mut effects.mirror),
        (&framing, |effects| &mut effects.auto_framing),
        (&brightness, |effects| &mut effects.adjust_brightness),
        (&soft_focus, |effects| &mut effects.soft_focus),
    ];
    for (row, field) in switches {
        let calls = Rc::downgrade(calls);
        row.connect_active_notify(move |row| {
            let Some(calls) = calls.upgrade() else {
                return;
            };
            let mut changed = calls.look().effects;
            if *field(&mut changed) != row.is_active() {
                *field(&mut changed) = row.is_active();
                calls.set_effects(changed);
            }
        });
    }
    {
        let calls = Rc::downgrade(calls);
        strength.connect_selected_notify(move |row| {
            let (Some(calls), Some((_, level))) = (
                calls.upgrade(),
                effects::SOFT_FOCUS_LEVELS.get(row.selected() as usize),
            ) else {
                return;
            };
            let mut changed = calls.look().effects;
            if effects::soft_focus_level(changed.soft_focus_strength) != row.selected() as usize {
                changed.soft_focus_strength = *level;
                calls.set_effects(changed);
            }
        });
    }
    // The rows follow every change of the look, wherever it was made.
    {
        let rows = (
            background.downgrade(),
            [
                mirror.downgrade(),
                framing.downgrade(),
                brightness.downgrade(),
                soft_focus.downgrade(),
            ],
            strength.downgrade(),
        );
        let calls_weak = Rc::downgrade(calls);
        calls.watch_look(move || {
            let (Some(calls), Some(background), Some(strength)) =
                (calls_weak.upgrade(), rows.0.upgrade(), rows.2.upgrade())
            else {
                return false;
            };
            let (text, effects) = {
                let look = calls.look();
                (look.library.name(&look.pick), look.effects)
            };
            background.set_subtitle(&text);
            let actives = [
                effects.mirror,
                effects.auto_framing,
                effects.adjust_brightness,
                effects.soft_focus,
            ];
            for (row, active) in rows.1.iter().zip(actives) {
                if let Some(row) = row.upgrade() {
                    row.set_active(active);
                }
            }
            strength.set_selected(effects::soft_focus_level(effects.soft_focus_strength) as u32);
            strength.set_visible(effects.soft_focus);
            true
        });
    }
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
        DeviceRow::new(&gettext("Speaker"), move |choice| calls.set_output(choice))
    };
    let microphone = {
        let calls = calls.clone();
        DeviceRow::new(&gettext("Microphone"), move |choice| {
            calls.set_input(choice)
        })
    };
    let ringer = RingerRow::new(calls);
    let empty = calling::DeviceLists::default();
    speaker.fill(empty.output_entries(), &DeviceChoice::SystemDefault);
    ringer.fill(&empty.output_entries());
    microphone.fill(empty.input_entries(), &DeviceChoice::SystemDefault);
    let test_call = adw::ButtonRow::builder()
        .title(gettext("Make a Test Call"))
        .start_icon_name("call-start-symbolic")
        .build();
    {
        let calls = calls.clone();
        test_call.connect_activated(move |_| calls.test_call());
    }
    let audio = adw::PreferencesGroup::builder()
        .title(gettext("Audio Devices"))
        .build();
    audio.add(&speaker.row);
    audio.add(&ringer.row);
    audio.add(&microphone.row);
    audio.add(&test_call);

    let mic = calls.mic();
    let noise = switch_row(
        &gettext("Noise Suppression"),
        Some(&noise_detail()),
        mic.noise_suppression,
    );
    let gain = switch_row(
        &gettext("Automatically Adjust Mic Sensitivity"),
        None,
        mic.auto_gain,
    );
    let music = switch_row(&gettext("Music Mode"), None, mic.music_mode);
    let processing = adw::PreferencesGroup::builder()
        .title(gettext("Audio Settings"))
        .build();
    processing.add(&noise);
    processing.add(&gain);
    processing.add(&music);
    let sync_music = {
        let noise = noise.clone();
        move |music_mode: bool| {
            noise.set_sensitive(!music_mode);
            noise.set_subtitle(&if music_mode {
                music_mode_note()
            } else {
                noise_detail()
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
        .title(gettext("Devices"))
        .icon_name("audio-headphones-symbolic")
        .build();
    let test = Rc::new(calls.camera_test());
    let camera = {
        let (calls, test) = (calls.clone(), test.clone());
        DeviceRow::new(&gettext("Camera"), move |choice| {
            calls.set_camera(choice);
            test.restart();
        })
    };
    camera.fill(
        calling::camera::camera_entries(&[]),
        &DeviceChoice::SystemDefault,
    );
    let video = adw::PreferencesGroup::builder()
        .title(gettext("Video"))
        .build();
    video.add(&camera.row);
    for row in effect_rows(calls) {
        video.add(&row);
    }
    video.add(&test.widget);

    page.add(&audio);
    page.add(&processing);
    page.add(&video);

    let service = context.backend.calls.clone();
    // A camera plugged in while the page is open joins the list, and a camera test that failed
    // (no camera yet) starts again.
    {
        let (service, calls, camera) = (service.clone(), calls.clone(), camera.clone());
        let row = camera.row.clone();
        crate::ui::device_row::watch_cameras(&row, move || {
            let (service, calls, camera, test) =
                (service.clone(), calls.clone(), camera.clone(), test.clone());
            async move {
                let cameras = service.cameras().await;
                camera.fill(calling::camera::camera_entries(&cameras), &calls.camera());
                if test.failed() {
                    test.restart();
                }
            }
        });
    }
    let calls = calls.clone();
    glib::spawn_future_local(async move {
        let lists = service.devices().await;
        speaker.fill(lists.output_entries(), &calls.output());
        ringer.fill(&lists.output_entries());
        microphone.fill(lists.input_entries(), &calls.input());
        let cameras = service.cameras().await;
        camera.fill(calling::camera::camera_entries(&cameras), &calls.camera());
    });
    page
}

/// Rusty Teams' "Secondary ringer": a speaker that also plays the ringtone on incoming calls.
struct RingerRow {
    row: adw::ComboRow,
    calls: Rc<CallUi>,
    options: Rc<RefCell<Vec<crate::calls::ringer::RingerOption>>>,
    filling: Rc<Cell<bool>>,
}

impl RingerRow {
    fn new(calls: &Rc<CallUi>) -> RingerRow {
        let this = RingerRow {
            row: adw::ComboRow::builder()
                .title(crate::calls::ringer::title())
                .subtitle(crate::calls::ringer::detail())
                .build(),
            calls: calls.clone(),
            options: Rc::default(),
            filling: Rc::default(),
        };
        show_value_in_full(&this.row);
        let (calls, options, filling) = (calls.clone(), this.options.clone(), this.filling.clone());
        this.row.connect_selected_notify(move |row| {
            if filling.get() {
                return;
            }
            let picked = options
                .borrow()
                .get(row.selected() as usize)
                .map(|option| option.ringer.clone());
            if let Some(ringer) = picked {
                calls.set_second_ringer(ringer.as_ref());
            }
        });
        this
    }

    fn fill(&self, outputs: &[calling::DeviceEntry]) {
        let options = crate::calls::ringer::options(outputs, self.calls.second_ringer());
        self.filling.set(true);
        let labels: Vec<&str> = options.iter().map(|option| option.label.as_str()).collect();
        self.row.set_model(Some(&gtk::StringList::new(&labels)));
        let chosen = options.iter().position(|option| option.chosen).unwrap_or(0);
        self.row.set_selected(chosen as u32);
        *self.options.borrow_mut() = options;
        self.filling.set(false);
    }
}
