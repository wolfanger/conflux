//! A call in its own window, like Teams: the people in the call, the call's state and length,
//! and the controls. The microphone button mutes; its arrow opens the microphone menu with the
//! level row and the noise settings. The speaker button picks where the call plays.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::time::Instant;

use adw::prelude::*;
use calling::{CallCommand, CallHandle, CallUpdate, DeviceChoice, EndReason, MuteCommand};
use gtk::{gio, glib};
use tokio::sync::mpsc::UnboundedSender;

use super::CallUi;
use super::model::{self, CallModel, Changed, Tile};
use crate::calls::sounds::{Player, Tone};
use crate::calls::{CallInfo, CallKind};
use crate::ui::Ctx;

const LEVEL_CHILD: &str = "level";

pub fn choice_key(choice: &DeviceChoice) -> String {
    match choice {
        DeviceChoice::SystemDefault => String::new(),
        DeviceChoice::Device(key) => key.clone(),
    }
}

pub fn choice_from_key(key: &str) -> DeviceChoice {
    if key.is_empty() {
        DeviceChoice::SystemDefault
    } else {
        DeviceChoice::Device(key.to_owned())
    }
}

/// The microphone level as Teams draws it: a row of segments that light up with the level.
pub struct LevelMeter {
    pub widget: gtk::Box,
    segments: Vec<gtk::Box>,
    lit: Cell<u8>,
}

impl LevelMeter {
    pub fn new() -> LevelMeter {
        let widget = gtk::Box::builder()
            .spacing(3)
            .halign(gtk::Align::Center)
            .margin_top(6)
            .margin_bottom(6)
            .margin_start(12)
            .margin_end(12)
            .tooltip_text("Microphone level")
            .css_classes(["level-meter"])
            .build();
        let segments = (0..model::SEGMENTS)
            .map(|_| {
                let segment = gtk::Box::builder()
                    .width_request(7)
                    .height_request(10)
                    .css_classes(["level-segment"])
                    .build();
                widget.append(&segment);
                segment
            })
            .collect();
        LevelMeter {
            widget,
            segments,
            lit: Cell::new(0),
        }
    }

    pub fn set(&self, level: f32) {
        let lit = model::segments(level);
        if self.lit.replace(lit) == lit {
            return;
        }
        for (index, segment) in self.segments.iter().enumerate() {
            if index < usize::from(lit) {
                segment.add_css_class("lit");
            } else {
                segment.remove_css_class("lit");
            }
        }
    }
}

struct TileWidgets {
    ring: gtk::Box,
    muted: gtk::Image,
    caption: gtk::Label,
}

pub struct CallWindow {
    pub window: adw::ApplicationWindow,
    context: Ctx,
    calls: Weak<CallUi>,
    model: RefCell<CallModel>,
    commands: UnboundedSender<CallCommand>,
    title: adw::WindowTitle,
    stack: gtk::Stack,
    people: gtk::FlowBox,
    tiles: RefCell<Vec<(Tile, TileWidgets)>>,
    mic: adw::SplitButton,
    mic_popover: gtk::PopoverMenu,
    speaker_popover: gtk::PopoverMenu,
    meter: LevelMeter,
    actions: gio::SimpleActionGroup,
    end_page: adw::StatusPage,
    retry: gtk::Button,
    toasts: adw::ToastOverlay,
    ticker: RefCell<Option<glib::SourceId>>,
    ringback: RefCell<Option<Player>>,
}

impl CallWindow {
    pub fn new(
        app: &adw::Application,
        context: Ctx,
        calls: Weak<CallUi>,
        model: CallModel,
        handle: CallHandle,
    ) -> Rc<CallWindow> {
        let info = model.info.clone();
        let window = adw::ApplicationWindow::builder()
            .application(app)
            .title(&info.title)
            .icon_name(crate::APP_ID)
            .default_width(620)
            .default_height(520)
            .width_request(360)
            .height_request(400)
            .build();
        if context.backend.demo {
            window.add_css_class("devel");
        }
        window.add_css_class("call-window");

        let title = adw::WindowTitle::new(&info.title, "");
        let header = adw::HeaderBar::builder().title_widget(&title).build();
        let people = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            // The tiles only show who is there; focus belongs to the controls.
            .can_focus(false)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .homogeneous(true)
            .max_children_per_line(4)
            .min_children_per_line(1)
            .column_spacing(24)
            .row_spacing(24)
            .margin_top(24)
            .margin_bottom(24)
            .margin_start(24)
            .margin_end(24)
            .build();
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&people)
            .build();

        let meter = LevelMeter::new();
        let mic_popover = gtk::PopoverMenu::from_model(None::<&gio::MenuModel>);
        let speaker_popover = gtk::PopoverMenu::from_model(None::<&gio::MenuModel>);
        let mic = adw::SplitButton::builder()
            .icon_name("microphone-sensitivity-high-symbolic")
            .action_name("call.mute")
            .popover(&mic_popover)
            .dropdown_tooltip("Microphone")
            // The controls sit at the bottom: their menus open upwards.
            .direction(gtk::ArrowType::Up)
            .build();
        let speaker = gtk::MenuButton::builder()
            .icon_name("audio-speakers-symbolic")
            .tooltip_text("Speaker")
            .always_show_arrow(true)
            .direction(gtk::ArrowType::Up)
            .popover(&speaker_popover)
            .build();
        let leave = gtk::Button::builder()
            .child(
                &adw::ButtonContent::builder()
                    .icon_name("call-stop-symbolic")
                    .label("Leave")
                    .build(),
            )
            .action_name("call.hang-up")
            .tooltip_text("Leave (Ctrl+Shift+H)")
            .css_classes(["destructive-action", "pill", "leave"])
            .build();
        let controls = gtk::Box::builder()
            .spacing(12)
            .halign(gtk::Align::Center)
            .margin_top(12)
            .margin_bottom(18)
            .css_classes(["call-controls"])
            .build();
        controls.append(&mic);
        controls.append(&speaker);
        controls.append(&leave);

        let call_view = adw::ToolbarView::new();
        call_view.add_top_bar(&header);
        call_view.set_content(Some(&scroller));
        call_view.add_bottom_bar(&controls);

        let retry = gtk::Button::builder()
            .label(model::retry_label(info.kind))
            .halign(gtk::Align::Center)
            .css_classes(["pill", "suggested-action"])
            .build();
        let dismiss = gtk::Button::builder()
            .label("Dismiss")
            .halign(gtk::Align::Center)
            .css_classes(["pill"])
            .build();
        let end_buttons = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(12)
            .halign(gtk::Align::Center)
            .build();
        end_buttons.append(&retry);
        end_buttons.append(&dismiss);
        let end_page = adw::StatusPage::builder()
            .icon_name("call-stop-symbolic")
            .child(&end_buttons)
            .build();
        let end_view = adw::ToolbarView::new();
        end_view.add_top_bar(&adw::HeaderBar::new());
        end_view.set_content(Some(&end_page));

        let stack = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::Crossfade)
            .build();
        stack.add_named(&call_view, Some("call"));
        stack.add_named(&end_view, Some("ended"));
        let toasts = adw::ToastOverlay::new();
        toasts.set_child(Some(&stack));
        window.set_content(Some(&toasts));

        let CallHandle {
            commands, updates, ..
        } = handle;
        let this = Rc::new(CallWindow {
            window,
            context,
            calls,
            model: RefCell::new(model),
            commands,
            title,
            stack,
            people,
            tiles: RefCell::default(),
            mic,
            mic_popover,
            speaker_popover,
            meter,
            actions: gio::SimpleActionGroup::new(),
            end_page,
            retry,
            toasts,
            ticker: RefCell::default(),
            ringback: RefCell::default(),
        });
        this.add_actions();
        this.window.insert_action_group("call", Some(&this.actions));
        {
            let weak = Rc::downgrade(&this);
            dismiss.connect_clicked(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.window.close();
                }
            });
            let weak = Rc::downgrade(&this);
            this.retry.connect_clicked(move |_| {
                if let Some(this) = weak.upgrade() {
                    let info = this.model.borrow().info.clone();
                    this.window.close();
                    if let Some(calls) = this.calls.upgrade() {
                        calls.start(CallInfo {
                            incoming: false,
                            ..info
                        });
                    }
                }
            });
            let weak = Rc::downgrade(&this);
            this.window.connect_close_request(move |_| {
                // Closing the call window leaves the call, as in Teams.
                if let Some(this) = weak.upgrade()
                    && !this.model.borrow().ended()
                {
                    this.send(CallCommand::Hangup);
                }
                glib::Propagation::Proceed
            });
        }
        this.refresh_status();
        this.refresh_people();
        this.refresh_mute();
        this.refresh_devices();
        this.listen(updates);
        this
    }

    fn send(&self, command: CallCommand) {
        let _ = self.commands.send(command);
    }

    pub fn hang_up(&self) {
        self.send(CallCommand::Hangup);
    }

    pub fn toggle_mute(&self) {
        if self.model.borrow().can_unmute() && !self.ended() {
            self.send(CallCommand::Mute(MuteCommand::Toggle));
        }
    }

    pub fn ended(&self) -> bool {
        self.model.borrow().ended()
    }

    /// The saved device changed in the preferences: switch the running call too.
    pub fn select_input(&self, choice: DeviceChoice) {
        self.send(CallCommand::SelectInput(choice));
    }

    pub fn select_output(&self, choice: DeviceChoice) {
        self.send(CallCommand::SelectOutput(choice));
    }

    pub fn set_mic(&self, settings: calling::MicSettings) {
        self.model.borrow_mut().mic = settings;
        self.send(CallCommand::SetMicSettings(settings));
        self.refresh_mic_actions();
    }

    fn add_actions(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        let mute = gio::SimpleAction::new("mute", None);
        mute.connect_activate(move |_, _| {
            if let Some(this) = weak.upgrade()
                && this.model.borrow().can_unmute()
            {
                this.send(CallCommand::Mute(MuteCommand::Toggle));
            }
        });
        let weak = Rc::downgrade(self);
        let hang_up = gio::SimpleAction::new("hang-up", None);
        hang_up.connect_activate(move |_, _| {
            if let Some(this) = weak.upgrade() {
                this.send(CallCommand::Hangup);
            }
        });
        let weak = Rc::downgrade(self);
        let input = gio::SimpleAction::new_stateful(
            "input",
            Some(glib::VariantTy::STRING),
            &String::new().to_variant(),
        );
        input.connect_activate(move |action, parameter| {
            let (Some(this), Some(key)) = (
                weak.upgrade(),
                parameter.and_then(|value| value.get::<String>()),
            ) else {
                return;
            };
            action.set_state(&key.to_variant());
            if let Some(calls) = this.calls.upgrade() {
                calls.set_input(choice_from_key(&key));
            }
        });
        let weak = Rc::downgrade(self);
        let output = gio::SimpleAction::new_stateful(
            "output",
            Some(glib::VariantTy::STRING),
            &String::new().to_variant(),
        );
        output.connect_activate(move |action, parameter| {
            let (Some(this), Some(key)) = (
                weak.upgrade(),
                parameter.and_then(|value| value.get::<String>()),
            ) else {
                return;
            };
            action.set_state(&key.to_variant());
            if let Some(calls) = this.calls.upgrade() {
                calls.set_output(choice_from_key(&key));
            }
        });
        self.actions.add_action(&mute);
        self.actions.add_action(&hang_up);
        self.actions.add_action(&input);
        self.actions.add_action(&output);
        type Flip = fn(&mut calling::MicSettings);
        let switches: [(&str, Flip); 3] = [
            ("noise-suppression", |mic| {
                mic.noise_suppression = !mic.noise_suppression
            }),
            ("auto-gain", |mic| mic.auto_gain = !mic.auto_gain),
            ("music-mode", |mic| mic.music_mode = !mic.music_mode),
        ];
        for (name, flip) in switches {
            let action = gio::SimpleAction::new_stateful(name, None, &false.to_variant());
            let weak = Rc::downgrade(self);
            action.connect_activate(move |_, _| {
                let Some(this) = weak.upgrade() else {
                    return;
                };
                let mut settings = this.model.borrow().mic;
                flip(&mut settings);
                if let Some(calls) = this.calls.upgrade() {
                    calls.set_mic(settings);
                }
            });
            self.actions.add_action(&action);
        }
    }

    fn action(&self, name: &str) -> Option<gio::SimpleAction> {
        self.actions
            .lookup_action(name)
            .and_then(|action| action.downcast::<gio::SimpleAction>().ok())
    }

    fn listen(self: &Rc<Self>, mut updates: tokio::sync::mpsc::UnboundedReceiver<CallUpdate>) {
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            while let Some(update) = updates.recv().await {
                let Some(this) = weak.upgrade() else {
                    return;
                };
                if this.apply(update) {
                    return;
                }
            }
            // The engine went away without saying how the call ended.
            if let Some(this) = weak.upgrade()
                && !this.ended()
            {
                this.apply(CallUpdate::State(calling::CallState::Ended {
                    reason: EndReason::Dropped,
                }));
            }
        });
    }

    /// True once the call ended.
    fn apply(self: &Rc<Self>, update: CallUpdate) -> bool {
        let changed = self.model.borrow_mut().apply(update);
        match changed {
            Changed::Nothing => {}
            Changed::Status => {
                self.refresh_status();
                self.refresh_people();
            }
            Changed::People => self.refresh_people(),
            Changed::Muted => self.refresh_mute(),
            Changed::Devices => self.refresh_devices(),
            Changed::Level => self.meter.set(self.model.borrow().local_level),
            Changed::Notice(text) => {
                self.toasts.add_toast(adw::Toast::new(&text));
            }
            Changed::Ended(reason) => {
                self.finish(reason);
                return true;
            }
        }
        false
    }

    fn refresh_status(self: &Rc<Self>) {
        let model = self.model.borrow();
        self.title.set_subtitle(&model.status(Instant::now()));
        let connected = model.connected_since().is_some();
        let ringing = model.ringing_out();
        let output = model.output.clone();
        drop(model);
        if connected && self.ticker.borrow().is_none() {
            let weak = Rc::downgrade(self);
            let source = glib::timeout_add_seconds_local(1, move || {
                let Some(this) = weak.upgrade() else {
                    return glib::ControlFlow::Break;
                };
                let model = this.model.borrow();
                this.title.set_subtitle(&model.status(Instant::now()));
                glib::ControlFlow::Continue
            });
            *self.ticker.borrow_mut() = Some(source);
        }
        let playing = self.ringback.borrow().is_some();
        if ringing && !playing {
            *self.ringback.borrow_mut() = Player::play(Tone::Ringback, &output);
        } else if !ringing && playing {
            self.ringback.borrow_mut().take();
        }
    }

    fn avatar_size(count: usize) -> i32 {
        match count {
            0 | 1 => 128,
            2..=4 => 96,
            _ => 72,
        }
    }

    fn refresh_people(&self) {
        let tiles = self.model.borrow().tiles();
        let mut shown = self.tiles.borrow_mut();
        let same_people = shown.len() == tiles.len()
            && shown
                .iter()
                .zip(&tiles)
                .all(|((old, _), new)| old.mri == new.mri && old.name == new.name);
        if same_people {
            for ((old, widgets), new) in shown.iter_mut().zip(tiles) {
                Self::update_tile(widgets, &new);
                *old = new;
            }
            return;
        }
        while let Some(child) = self.people.first_child() {
            self.people.remove(&child);
        }
        let size = Self::avatar_size(tiles.len());
        // As many columns as people, up to four, so a single person sits in the middle.
        self.people
            .set_max_children_per_line(tiles.len().clamp(1, 4) as u32);
        *shown = tiles
            .into_iter()
            .map(|tile| {
                let (widget, widgets) = self.tile_widget(&tile, size);
                self.people.append(&widget);
                Self::update_tile(&widgets, &tile);
                (tile, widgets)
            })
            .collect();
    }

    fn tile_widget(&self, tile: &Tile, size: i32) -> (gtk::Box, TileWidgets) {
        let avatar = self
            .context
            .avatar(tile.user_id.as_deref(), &tile.name, size);
        let ring = gtk::Box::builder()
            .halign(gtk::Align::Center)
            .css_classes(["speaking-ring"])
            .build();
        ring.append(&avatar);
        let muted = gtk::Image::builder()
            .icon_name("microphone-disabled-symbolic")
            .tooltip_text("Muted")
            .halign(gtk::Align::End)
            .valign(gtk::Align::End)
            .css_classes(["muted-badge"])
            .build();
        let overlay = gtk::Overlay::builder()
            .halign(gtk::Align::Center)
            .child(&ring)
            .build();
        overlay.add_overlay(&muted);
        let name = gtk::Label::builder()
            .label(&tile.name)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .max_width_chars(18)
            .css_classes(["title-4"])
            .build();
        let caption = gtk::Label::builder().css_classes(["dimmed"]).build();
        let widget = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .css_classes(["call-tile"])
            .build();
        widget.append(&overlay);
        widget.append(&name);
        widget.append(&caption);
        (
            widget,
            TileWidgets {
                ring,
                muted,
                caption,
            },
        )
    }

    fn update_tile(widgets: &TileWidgets, tile: &Tile) {
        if tile.speaking {
            widgets.ring.add_css_class("speaking");
        } else {
            widgets.ring.remove_css_class("speaking");
        }
        widgets.muted.set_visible(tile.muted);
        widgets.caption.set_label(tile.caption.unwrap_or_default());
        widgets.caption.set_visible(tile.caption.is_some());
    }

    fn refresh_mute(&self) {
        let model = self.model.borrow();
        let (icon, tooltip) = if model.mic_on() {
            (
                "microphone-sensitivity-high-symbolic",
                "Mute (Ctrl+Shift+M)",
            )
        } else if model.listen_only {
            ("microphone-disabled-symbolic", model::NO_MICROPHONE)
        } else {
            ("microphone-disabled-symbolic", "Unmute (Ctrl+Shift+M)")
        };
        self.mic.set_icon_name(icon);
        self.mic.set_tooltip_text(Some(tooltip));
        if model.mic_on() {
            self.mic.remove_css_class("muted");
        } else {
            self.mic.add_css_class("muted");
        }
        if let Some(action) = self.action("mute") {
            action.set_enabled(model.can_unmute());
        }
        drop(model);
        self.meter.set(0.);
    }

    fn refresh_mic_actions(&self) {
        let mic = self.model.borrow().mic;
        for (name, on) in [
            ("noise-suppression", mic.noise_suppression),
            ("auto-gain", mic.auto_gain),
            ("music-mode", mic.music_mode),
        ] {
            if let Some(action) = self.action(name) {
                action.set_state(&on.to_variant());
            }
        }
        // Music mode sends the microphone untouched: no noise suppression.
        if let Some(action) = self.action("noise-suppression") {
            action.set_enabled(!mic.music_mode);
        }
    }

    fn refresh_devices(&self) {
        let model = self.model.borrow();
        if let Some(action) = self.action("input") {
            action.set_state(&choice_key(&model.input).to_variant());
        }
        if let Some(action) = self.action("output") {
            action.set_state(&choice_key(&model.output).to_variant());
        }

        let devices = gio::Menu::new();
        if model.listen_only {
            let item = gio::MenuItem::new(Some(model::NO_MICROPHONE), Some("call.none"));
            devices.append_item(&item);
        } else {
            for entry in model.input_entries() {
                let item = gio::MenuItem::new(Some(&entry.label), None);
                item.set_action_and_target_value(
                    Some("call.input"),
                    Some(&choice_key(&entry.choice).to_variant()),
                );
                devices.append_item(&item);
            }
        }
        let level = gio::Menu::new();
        let item = gio::MenuItem::new(None, None);
        item.set_attribute_value("custom", Some(&LEVEL_CHILD.to_variant()));
        level.append_item(&item);
        let processing = gio::Menu::new();
        processing.append(Some("Noise suppression"), Some("call.noise-suppression"));
        processing.append(
            Some("Automatically adjust mic sensitivity"),
            Some("call.auto-gain"),
        );
        processing.append(Some("Music mode"), Some("call.music-mode"));
        let mic_menu = gio::Menu::new();
        mic_menu.append_section(Some("Microphone"), &devices);
        mic_menu.append_section(None, &level);
        mic_menu.append_section(None, &processing);

        let outputs = gio::Menu::new();
        for entry in model.output_entries() {
            let item = gio::MenuItem::new(Some(&entry.label), None);
            item.set_action_and_target_value(
                Some("call.output"),
                Some(&choice_key(&entry.choice).to_variant()),
            );
            outputs.append_item(&item);
        }
        let speaker_menu = gio::Menu::new();
        speaker_menu.append_section(Some("Speaker"), &outputs);
        drop(model);

        if self.meter.widget.parent().is_some() {
            self.mic_popover.remove_child(&self.meter.widget);
        }
        self.mic_popover.set_menu_model(Some(&mic_menu));
        self.mic_popover.add_child(&self.meter.widget, LEVEL_CHILD);
        self.speaker_popover.set_menu_model(Some(&speaker_menu));
        self.refresh_mic_actions();
    }

    fn finish(self: &Rc<Self>, reason: EndReason) {
        if let Some(source) = self.ticker.borrow_mut().take() {
            source.remove();
        }
        self.ringback.borrow_mut().take();
        let kind = self.model.borrow().info.kind;
        let output = self.model.borrow().output.clone();
        if let Some(calls) = self.calls.upgrade() {
            calls.call_ended(&reason, &output);
        }
        match model::end_screen(&reason, kind) {
            Some((heading, description)) if self.window.is_visible() => {
                self.end_page.set_title(heading);
                self.end_page.set_description(Some(description));
                let can_retry =
                    kind == CallKind::Test || self.model.borrow().info.conversation_id.is_some();
                self.retry.set_visible(can_retry);
                self.stack.set_visible_child_name("ended");
                self.title.set_subtitle("");
            }
            _ => self.window.close(),
        }
    }
}
