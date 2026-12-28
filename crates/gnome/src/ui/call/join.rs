//! Joining meetings, after Rusty Teams (`crates/app/src/views/prejoin_view.rs`, `join_dialog.rs`,
//! `crates/app-state/src/call/join.rs`): the Join button of a meeting chat, meeting links,
//! "Join with a meeting ID", and the pre-join screen where you pick camera, microphone and
//! devices before "Join Now".

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use adw::prelude::*;
use calling::blur::BlurSettings;
use calling::effects::EffectsThread;
use calling::video_frame::{VideoKey, VideoPicture, bgra_from_i420, picture_from_i420};
use calling::video_pattern::{PatternKind, pattern_frame};
use calling::{CallUpdate, DeviceChoice, MeetingTarget, VideoHub};
use gtk::glib;

use super::CallUi;
use super::window::{sized, texture};
use crate::calls::Running;
use crate::calls::effects::BackgroundApplier;
use crate::calls::meeting::{self, Join, JoinOptions};
use crate::i18n::{gettext, tr};
use crate::ui::device_row::DeviceRow;

fn choose_av() -> String {
    gettext("Choose your video and audio settings, then join")
}

fn camera_off() -> String {
    gettext("Your camera is off")
}

fn starting_camera() -> String {
    gettext("Starting camera…")
}

/// Rusty Teams' `settings.devices.camera_in_use`.
fn camera_in_use() -> String {
    gettext("Camera is in use by the call")
}

fn join_by_id() -> String {
    gettext("Join With a Meeting ID")
}
const PREVIEW_WIDTH: u32 = 640;
const PREVIEW_SIZE: (i32, i32) = (400, 225);
/// The preview in a narrow window, down to GNOME's 360 px.
const PREVIEW_NARROW: (i32, i32) = (288, 162);
const PREVIEW_TICK: Duration = Duration::from_millis(33);
/// The demo paints a test pattern at this many ticks per frame instead of opening a camera.
const DEMO_FRAME_TICKS: u32 = 3;

/// The camera before joining and in Preferences, as in Rusty Teams' `CameraPreview`: the
/// capture thread runs the chosen background and effects and hands pictures to a hub, the window
/// paints the newest one, mirrored when "Mirror my video" is on.
struct CameraPreview {
    hub: Arc<VideoHub>,
    _updates: tokio::sync::mpsc::UnboundedReceiver<CallUpdate>,
    capture: RefCell<Option<calling::capture::Capture>>,
    failure: Arc<Mutex<Option<String>>>,
    demo: bool,
    tick: Cell<u32>,
    blur: Arc<BlurSettings>,
    applier: BackgroundApplier,
    /// The look's revision put on `blur` last.
    applied: Cell<Option<u64>>,
    /// The demo's test pattern goes through the effects only while some are on.
    demo_effects: RefCell<Option<EffectsThread>>,
}

impl CameraPreview {
    fn new(demo: bool) -> Self {
        let (sender, updates) = tokio::sync::mpsc::unbounded_channel();
        CameraPreview {
            hub: VideoHub::new(sender),
            _updates: updates,
            capture: RefCell::default(),
            failure: Arc::default(),
            demo,
            tick: Cell::new(0),
            blur: Arc::default(),
            applier: BackgroundApplier::default(),
            applied: Cell::default(),
            demo_effects: RefCell::default(),
        }
    }

    /// Puts the saved background and effects on the camera when they changed.
    fn sync(&self, calls: &Rc<CallUi>) {
        let revision = calls.look_revision();
        if self.applied.get() == Some(revision) {
            return;
        }
        self.applied.set(Some(revision));
        self.blur.set_effects(calls.look().effects);
        self.applier.apply(&self.blur, calls.background_choice());
    }

    fn start(&self, choice: &DeviceChoice) {
        self.stop();
        if self.demo {
            return;
        }
        let _runtime = crate::runtime::runtime().enter();
        let (hub, failure, mirror) = (self.hub.clone(), self.failure.clone(), self.blur.clone());
        let started = calling::camera::start_camera(
            choice,
            calling::VideoQuality::Auto,
            self.blur.clone(),
            calling::camera::CameraCaptureStats::new(),
            |_| {},
            move |buffer| {
                if let Some(mut picture) = picture_from_i420(buffer, PREVIEW_WIDTH) {
                    if mirror.effects().mirror {
                        picture.flip_horizontally();
                    }
                    hub.publish(VideoKey::LocalCamera, picture);
                }
            },
            move |reason| *failure.lock().expect("preview failure") = Some(reason),
            |_| {},
        );
        match started {
            Ok(capture) => *self.capture.borrow_mut() = Some(capture),
            Err(error) => *self.failure.lock().expect("preview failure") = Some(error.to_string()),
        }
    }

    /// Lets the camera go; closing it can take a moment, so not on the UI thread. A failure
    /// goes too: nothing may start a stopped preview again because it once failed.
    fn stop(&self) {
        *self.failure.lock().expect("preview failure") = None;
        self.demo_effects.borrow_mut().take();
        if let Some(capture) = self.capture.borrow_mut().take() {
            std::thread::spawn(move || drop(capture));
        }
    }

    fn latest(&self) -> Option<Arc<VideoPicture>> {
        if self.demo {
            let tick = self.tick.get() + 1;
            self.tick.set(tick);
            if !self.blur.active() {
                self.demo_effects.borrow_mut().take();
                return tick.is_multiple_of(DEMO_FRAME_TICKS).then(|| {
                    let mut picture = bgra_from_i420(pattern_frame(PatternKind::Camera, tick));
                    if self.blur.effects().mirror {
                        picture.flip_horizontally();
                    }
                    Arc::new(picture)
                });
            }
            if tick.is_multiple_of(DEMO_FRAME_TICKS) {
                let mut effects = self.demo_effects.borrow_mut();
                if effects.is_none() {
                    let (hub, mirror) = (self.hub.clone(), self.blur.clone());
                    *effects = EffectsThread::spawn(self.blur.clone(), move |frame| {
                        let mut picture = bgra_from_i420(frame);
                        if mirror.effects().mirror {
                            picture.flip_horizontally();
                        }
                        hub.publish(VideoKey::LocalCamera, picture);
                    })
                    .ok();
                }
                if let Some(effects) = effects.as_ref() {
                    effects.submit(pattern_frame(PatternKind::Camera, tick));
                }
            }
        }
        self.hub
            .drain()
            .into_iter()
            .filter(|(key, _)| *key == VideoKey::LocalCamera)
            .map(|(_, picture)| picture)
            .next_back()
    }

    fn failure(&self) -> Option<String> {
        self.failure.lock().expect("preview failure").clone()
    }

    /// The chosen picture could not be used: the camera stays covered and the preview says so,
    /// as Rusty Teams' pre-join and Settings previews (`background_failed`).
    fn background_failed(&self) -> bool {
        self.applier.failed()
    }
}

/// Rusty Teams' `BACKGROUND_IMAGE_FAILED_NOTICE` in the previews.
fn background_failed_text() -> String {
    super::model::notice_text(calling::notices::BACKGROUND_IMAGE_FAILED_NOTICE)
}

impl CallUi {
    /// The Join button of a meeting chat or channel: the running meeting, or else the chat's
    /// meeting from its join link, or from its organizer and tenant when the chat has no link,
    /// as Rusty Teams does (#1073).
    pub fn join_chat_meeting(self: &Rc<Self>, chat_id: &str, title: &str) {
        if self.in_call() {
            self.present();
            return;
        }
        let this = self.clone();
        let (chat_id, title) = (chat_id.to_owned(), title.to_owned());
        glib::spawn_future_local(async move {
            let backend = &this.context.backend;
            let Some(running) = this.running_call(&chat_id).await else {
                return;
            };
            let me = this.context.me();
            let chat = this.store().chat(&chat_id).ok().flatten();
            let group = chat.filter(|chat| crate::calls::has_group_room(chat, me.as_deref()));
            match (running, group) {
                (Ok(Running::Yes(target)), _) => {
                    this.prejoin(target, title, Some(chat_id), None);
                    return;
                }
                (Ok(Running::Unnamed), Some(chat)) => {
                    let camera_on = JoinOptions::load(this.store()).camera_on;
                    match crate::calls::chat_call(&chat, me.as_deref(), true, camera_on) {
                        Some(room) => this.start(room),
                        None => this.notice(&meeting::unavailable()),
                    }
                    return;
                }
                (Err(notice), Some(_)) => {
                    this.notice(&notice);
                    return;
                }
                // A meeting chat's meeting can also be joined by its link.
                _ => {}
            }
            match backend.meeting_join(&chat_id).await {
                Some(teams_core::ChatMeeting { url: Some(url), .. }) if this.join_link(&url) => {}
                Some(teams_core::ChatMeeting {
                    target: Some(target),
                    ..
                }) => this.prejoin(meeting::target_of(&target), title, Some(chat_id), None),
                _ => this.notice(&meeting::unavailable()),
            }
        });
    }

    /// Meet now in a channel's header, as Rusty Teams' `start_channel_meeting`: the meeting has
    /// no post yet, so the call joins the channel without one and the calling service posts
    /// the thread's "Meeting started" root, as for the Teams web client.
    pub fn start_channel_meeting(self: &Rc<Self>, channel_id: &str, title: &str) {
        if self.in_call() {
            self.present();
            return;
        }
        if self.meet_now_pending.get() {
            return;
        }
        let thread_id = channel_id.to_owned();
        let target = move |tenant_id: String, organizer_id: String| MeetingTarget {
            thread_id,
            message_id: None,
            tenant_id,
            organizer_id,
            meeting_data: None,
        };
        let (channel_id, title) = (channel_id.to_owned(), title.to_owned());
        let backend = &self.context.backend;
        if backend.demo {
            let target = target("demo-tenant".to_owned(), "demo-organizer".to_owned());
            self.prejoin(target, title, Some(channel_id), None);
            return;
        }
        let Some(organizer_id) = backend.me() else {
            self.notice(&meeting::not_connected());
            return;
        };
        self.meet_now_pending.set(true);
        let (this, generation) = (self.clone(), self.staged.get());
        glib::spawn_future_local(async move {
            let tenant_id = this.context.backend.my_tenant_id().await;
            this.meet_now_pending.set(false);
            // A call or pre-join that opened meanwhile wins, also a call that already ended.
            if this.in_call() || this.staged.get() != generation {
                return;
            }
            match tenant_id {
                Some(tenant_id) => this.prejoin(
                    target(tenant_id, organizer_id),
                    title,
                    Some(channel_id),
                    None,
                ),
                None => this.notice(&meeting::meet_now_failed()),
            }
        });
    }

    /// Joins from a Teams meeting link. False when the text is no meeting link.
    pub fn join_link(self: &Rc<Self>, link: &str) -> bool {
        match meeting::from_link(link) {
            Some(join) => {
                self.join(join, meeting::thread_root(link));
                true
            }
            None => false,
        }
    }

    /// `thread_root`: a channel meeting's post, from its link.
    fn join(self: &Rc<Self>, join: Join, thread_root: Option<String>) {
        if self.in_call() {
            self.present();
            return;
        }
        match join {
            Join::Target(target) => self.prejoin_known(target, thread_root),
            Join::Code(code) => {
                let this = self.clone();
                glib::spawn_future_local(async move {
                    match this.context.backend.calls.resolve_meeting(&code).await {
                        Ok(target) => this.prejoin_known(target, None),
                        Err(notice) => this.notice(&notice),
                    }
                });
            }
        }
    }

    /// A meeting from a link or an ID: titled after its chat when you have it, else untitled
    /// (`CallInfo::shown_title` names it). A channel meeting's chat is the channel's, in its
    /// post's thread.
    fn prejoin_known(self: &Rc<Self>, target: MeetingTarget, thread_root: Option<String>) {
        let chat = self.store().chat(&target.thread_id).ok().flatten();
        let title = chat
            .as_ref()
            .map(|chat| chat.title.clone())
            .unwrap_or_default();
        let conversation_id = chat
            .map(|chat| chat.id)
            .or_else(|| thread_root.is_some().then(|| target.thread_id.clone()));
        self.prejoin(target, title, conversation_id, thread_root);
    }

    fn start_meeting(
        self: &Rc<Self>,
        target: MeetingTarget,
        title: String,
        conversation_id: Option<String>,
        thread_root: Option<String>,
        options: JoinOptions,
    ) {
        if self.in_call() {
            self.present();
            return;
        }
        let info = meeting::info(target, title, conversation_id, thread_root, options);
        let handle = self.context.backend.calls.start(&info);
        for command in options.commands_after_join() {
            let _ = handle.commands.send(command);
        }
        self.open(info, handle);
    }

    /// "Join with a meeting ID": the ID (or a whole invitation link) and the passcode.
    pub fn show_join_by_id(self: &Rc<Self>, parent: &impl IsA<gtk::Widget>) {
        let id = adw::EntryRow::builder()
            .title(gettext("Meeting ID"))
            .build();
        let passcode = adw::EntryRow::builder()
            .title(gettext("Passcode (if the invitation has one)"))
            .build();
        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["boxed-list"])
            .build();
        list.append(&id);
        list.append(&passcode);
        let hint = gtk::Label::builder()
            .label(meeting::bad_id())
            .css_classes(["caption", "error"])
            .xalign(0.0)
            .wrap(true)
            .visible(false)
            .build();
        let content = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(12)
            .build();
        content.append(&list);
        content.append(&hint);
        let dialog = adw::AlertDialog::builder()
            .heading(join_by_id())
            .extra_child(&content)
            .close_response("cancel")
            .default_response("join")
            .build();
        dialog.add_response("cancel", &gettext("Cancel"));
        dialog.add_response("join", &gettext("Join"));
        dialog.set_response_appearance("join", adw::ResponseAppearance::Suggested);
        dialog.set_response_enabled("join", false);
        let check = {
            let (dialog, id, passcode, hint) =
                (dialog.clone(), id.clone(), passcode.clone(), hint.clone());
            move || {
                let text = id.text();
                let valid = meeting::from_id(&text, &passcode.text()).is_ok();
                dialog.set_response_enabled("join", valid);
                hint.set_visible(!valid && !text.trim().is_empty());
            }
        };
        for row in [&id, &passcode] {
            let check = check.clone();
            row.connect_changed(move |_| check());
        }
        // Enter joins, through the dialog's default response.
        id.set_activates_default(true);
        passcode.set_activates_default(true);
        let this = self.clone();
        dialog.connect_response(Some("join"), move |_, _| {
            if let Ok(join) = meeting::from_id(&id.text(), &passcode.text()) {
                this.join(join, meeting::thread_root(&id.text()));
            }
        });
        dialog.present(Some(parent));
    }

    /// The pre-join screen: your video or "Your camera is off", camera and microphone on or off,
    /// the devices, Cancel and "Join Now".
    pub(super) fn prejoin(
        self: &Rc<Self>,
        target: MeetingTarget,
        title: String,
        conversation_id: Option<String>,
        thread_root: Option<String>,
    ) {
        if self.in_call() {
            self.present();
            return;
        }
        // A join of another meeting replaces the one waiting, as Rusty Teams'
        // `stage_meeting_join`.
        let open = self.prejoin.borrow().as_ref().and_then(|(window, open)| {
            let window = window.upgrade().filter(|window| window.is_visible())?;
            Some((window, same_meeting(open, &target)))
        });
        if let Some((open, same)) = open {
            if same {
                open.present();
                return;
            }
            open.close();
        }
        let shown = target.clone();
        let shown_title = if title.is_empty() {
            meeting::meeting_title()
        } else {
            title.clone()
        };
        let options = Rc::new(Cell::new(JoinOptions::load(self.store())));
        let preview = Rc::new(CameraPreview::new(self.context.backend.demo));
        let window = adw::Window::builder()
            .application(&self.app)
            .title(&shown_title)
            .default_width(760)
            .default_height(680)
            .width_request(360)
            .height_request(400)
            .build();
        window.add_css_class("call-window");
        // Escape leaves, as Cancel does.
        let keys = gtk::ShortcutController::new();
        keys.add_shortcut(gtk::Shortcut::new(
            gtk::ShortcutTrigger::parse_string("Escape"),
            Some(gtk::NamedAction::new("window.close")),
        ));
        window.add_controller(keys);

        let picture = gtk::Picture::builder()
            .content_fit(gtk::ContentFit::Cover)
            .build();
        let me = self.context.me();
        let name = self.context.backend.my_name().unwrap_or_default();
        let off_page = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(12)
            .valign(gtk::Align::Center)
            .build();
        off_page.append(&self.context.avatar(me.as_deref(), &name, 96));
        off_page.append(
            &gtk::Label::builder()
                .label(camera_off())
                .css_classes(["screen-label"])
                .build(),
        );
        let starting = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(12)
            .valign(gtk::Align::Center)
            .build();
        starting.append(&adw::Spinner::builder().height_request(32).build());
        starting.append(
            &gtk::Label::builder()
                .label(starting_camera())
                .css_classes(["screen-label"])
                .build(),
        );
        let failed = gtk::Label::builder()
            .wrap(true)
            .justify(gtk::Justification::Center)
            .css_classes(["screen-label"])
            .build();
        let stage = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::Crossfade)
            .css_classes(["prejoin-stage"])
            .overflow(gtk::Overflow::Hidden)
            .build();
        stage.add_named(&picture, Some("video"));
        stage.add_named(&off_page, Some("off"));
        stage.add_named(&starting, Some("starting"));
        stage.add_named(&failed, Some("failed"));
        let stage_box = sized(stage.upcast_ref(), PREVIEW_SIZE.0, PREVIEW_SIZE.1);
        stage.set_size_request(PREVIEW_SIZE.0, PREVIEW_SIZE.1);
        // A narrow window shrinks the preview instead of cutting it off.
        let narrow = adw::Breakpoint::new(adw::BreakpointCondition::new_length(
            adw::BreakpointConditionLengthType::MaxWidth,
            f64::from(PREVIEW_SIZE.0 + 60),
            adw::LengthUnit::Sp,
        ));
        narrow.add_setter(&stage, "width-request", Some(&PREVIEW_NARROW.0.to_value()));
        narrow.add_setter(&stage, "height-request", Some(&PREVIEW_NARROW.1.to_value()));
        window.add_breakpoint(narrow);

        let camera = gtk::ToggleButton::builder()
            .css_classes(["circular"])
            .build();
        let mic = gtk::ToggleButton::builder()
            .css_classes(["circular"])
            .build();
        let toggles = gtk::Box::builder()
            .spacing(12)
            .halign(gtk::Align::Center)
            .css_classes(["call-controls"])
            .build();
        toggles.append(&camera);
        toggles.append(&mic);
        // Rusty Teams' pre-join background menu: here the picker of the call's camera menu.
        let background = gtk::Button::builder()
            .icon_name("image-x-generic-symbolic")
            .tooltip_text(gettext("Background"))
            .css_classes(["circular"])
            .build();
        {
            let calls = Rc::downgrade(self);
            background.connect_clicked(move |button| {
                if let Some(calls) = calls.upgrade() {
                    calls.show_backgrounds(button);
                }
            });
        }
        toggles.append(&background);

        let calls = self.clone();
        let camera_row = {
            let (calls, preview, options) = (calls.clone(), preview.clone(), options.clone());
            DeviceRow::new(&gettext("Camera"), move |choice| {
                calls.set_camera(choice.clone());
                if options.get().camera_on {
                    preview.start(&choice);
                }
            })
        };
        let mic_row = {
            let calls = calls.clone();
            DeviceRow::new(&gettext("Microphone"), move |choice| {
                calls.set_input(choice)
            })
        };
        let speaker_row = {
            let calls = calls.clone();
            DeviceRow::new(&gettext("Speaker"), move |choice| calls.set_output(choice))
        };
        camera_row.fill(
            calling::camera::camera_entries(&[]),
            &DeviceChoice::SystemDefault,
        );
        let empty = calling::DeviceLists::default();
        mic_row.fill(empty.input_entries(), &DeviceChoice::SystemDefault);
        speaker_row.fill(empty.output_entries(), &DeviceChoice::SystemDefault);
        let devices = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["boxed-list"])
            .build();
        devices.append(&camera_row.row);
        devices.append(&mic_row.row);
        devices.append(&speaker_row.row);
        {
            let service = self.context.backend.calls.clone();
            let (calls, camera_row) = (calls.clone(), camera_row.clone());
            glib::spawn_future_local(async move {
                let lists = service.devices().await;
                mic_row.fill(lists.input_entries(), &calls.input());
                speaker_row.fill(lists.output_entries(), &calls.output());
                let cameras = service.cameras().await;
                camera_row.fill(calling::camera::camera_entries(&cameras), &calls.camera());
            });
        }
        // A camera plugged in while the screen is open joins the list, and a preview that
        // failed (no camera yet) starts again.
        {
            let row = camera_row.row.clone();
            let service = self.context.backend.calls.clone();
            let (calls, preview, options) = (calls.clone(), preview.clone(), options.clone());
            crate::ui::device_row::watch_cameras(&row, move || {
                let (service, calls, preview, options, camera_row) = (
                    service.clone(),
                    calls.clone(),
                    preview.clone(),
                    options.clone(),
                    camera_row.clone(),
                );
                async move {
                    let cameras = service.cameras().await;
                    camera_row.fill(calling::camera::camera_entries(&cameras), &calls.camera());
                    if options.get().camera_on && preview.failure().is_some() {
                        preview.start(&calls.camera());
                    }
                }
            });
        }

        let cancel = gtk::Button::builder()
            .label(gettext("Cancel"))
            .css_classes(["pill"])
            .build();
        let join = gtk::Button::builder()
            .label(gettext("Join Now"))
            .css_classes(["pill", "suggested-action"])
            .build();
        let buttons = gtk::Box::builder()
            .spacing(12)
            .halign(gtk::Align::Center)
            .build();
        buttons.append(&cancel);
        buttons.append(&join);

        let column = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(12)
            .margin_top(6)
            .margin_bottom(18)
            .margin_start(24)
            .margin_end(24)
            .build();
        column.append(
            &gtk::Label::builder()
                .label(choose_av())
                .wrap(true)
                .css_classes(["dimmed"])
                .build(),
        );
        column.append(&stage_box);
        column.append(&toggles);
        column.append(&devices);
        column.append(&buttons);
        let clamp = adw::Clamp::builder()
            .maximum_size(440)
            .child(&column)
            .build();
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .child(&clamp)
            .build();
        let view = adw::ToolbarView::new();
        view.add_top_bar(
            &adw::HeaderBar::builder()
                .title_widget(&adw::WindowTitle::new(&shown_title, ""))
                .build(),
        );
        view.set_content(Some(&scroller));
        window.set_content(Some(&view));

        // Reflects the choices on the toggles and the stage, and starts or stops the camera.
        let refresh = {
            let (camera, mic, stage, preview, options, calls) = (
                camera.clone(),
                mic.clone(),
                stage.clone(),
                preview.clone(),
                options.clone(),
                calls.clone(),
            );
            move |restart: bool| {
                let current = options.get();
                camera.set_active(current.camera_on);
                camera.set_icon_name(if current.camera_on {
                    "camera-web-symbolic"
                } else {
                    "camera-disabled-symbolic"
                });
                camera.set_tooltip_text(Some(&if current.camera_on {
                    gettext("Turn Camera Off")
                } else {
                    gettext("Turn Camera On")
                }));
                mic.set_active(current.mic_on);
                mic.set_icon_name(if current.mic_on {
                    "microphone-sensitivity-high-symbolic"
                } else {
                    "microphone-disabled-symbolic"
                });
                mic.set_tooltip_text(Some(&if current.mic_on {
                    gettext("Mute")
                } else {
                    gettext("Unmute")
                }));
                if !restart {
                    return;
                }
                if current.camera_on {
                    stage.set_visible_child_name("starting");
                    preview.start(&calls.camera());
                } else {
                    preview.stop();
                    stage.set_visible_child_name("off");
                }
            }
        };
        let refresh = Rc::new(refresh);
        refresh(true);
        {
            let (options, refresh) = (options.clone(), refresh.clone());
            camera.connect_clicked(move |_| {
                let mut current = options.get();
                current.camera_on = !current.camera_on;
                options.set(current);
                refresh(true);
            });
        }
        {
            let (options, refresh) = (options.clone(), refresh.clone());
            mic.connect_clicked(move |_| {
                let mut current = options.get();
                current.mic_on = !current.mic_on;
                options.set(current);
                refresh(false);
            });
        }

        // Paints the newest camera picture.
        let painter = {
            let (preview, options, stage, picture, failed, calls) = (
                preview.clone(),
                options.clone(),
                stage.clone(),
                picture.clone(),
                failed.clone(),
                Rc::downgrade(self),
            );
            glib::timeout_add_local(PREVIEW_TICK, move || {
                if !options.get().camera_on {
                    return glib::ControlFlow::Continue;
                }
                if let Some(calls) = calls.upgrade() {
                    preview.sync(&calls);
                }
                if let Some(detail) = preview.failure() {
                    failed.set_label(&tr!("Camera could not start: {detail}", detail = detail));
                    stage.set_visible_child_name("failed");
                } else if preview.background_failed() {
                    failed.set_label(&background_failed_text());
                    stage.set_visible_child_name("failed");
                } else if let Some(texture) = preview.latest().and_then(texture) {
                    picture.set_paintable(Some(&texture));
                    stage.set_visible_child_name("video");
                }
                glib::ControlFlow::Continue
            })
        };
        let painter = RefCell::new(Some(painter));
        {
            let preview = preview.clone();
            window.connect_close_request(move |_| {
                preview.stop();
                if let Some(source) = painter.borrow_mut().take() {
                    source.remove();
                }
                glib::Propagation::Proceed
            });
        }
        // Weak: the window holds these buttons, so a strong hold would keep it alive after
        // it closed.
        {
            let window = window.downgrade();
            cancel.connect_clicked(move |_| {
                if let Some(window) = window.upgrade() {
                    window.close();
                }
            });
        }
        {
            let window = window.downgrade();
            let store = self.clone();
            join.connect_clicked(move |_| {
                let chosen = options.get();
                chosen.save(store.store());
                if let Some(window) = window.upgrade() {
                    window.close();
                }
                calls.start_meeting(
                    target.clone(),
                    title.clone(),
                    conversation_id.clone(),
                    thread_root.clone(),
                    chosen,
                );
            });
        }
        *self.prejoin.borrow_mut() = Some((window.downgrade(), shown));
        self.staged.set(self.staged.get() + 1);
        window.present();
        join.grab_focus();
    }
}

/// The pre-join window waiting for `open` shows the meeting a join of `next` asks for: the same
/// thread and message.
fn same_meeting(open: &MeetingTarget, next: &MeetingTarget) -> bool {
    open.thread_id == next.thread_id && open.message_id == next.message_id
}

/// Preferences › Devices' camera test, as Rusty Teams' Settings preview: the camera with its
/// background and effects while the page is shown, nothing while it is hidden or a call holds
/// the camera.
pub struct CameraTest {
    pub widget: gtk::Widget,
    restart: Rc<dyn Fn()>,
    preview: Rc<CameraPreview>,
}

impl CameraTest {
    /// Another camera was picked.
    pub fn restart(&self) {
        (self.restart)();
    }

    /// The camera did not start.
    pub fn failed(&self) -> bool {
        self.preview.failure().is_some()
    }
}

impl CallUi {
    pub fn camera_test(self: &Rc<Self>) -> CameraTest {
        let preview = Rc::new(CameraPreview::new(self.context.backend.demo));
        let test_preview = preview.clone();
        let picture = gtk::Picture::builder()
            .content_fit(gtk::ContentFit::Cover)
            .build();
        let status = gtk::Label::builder()
            .wrap(true)
            .justify(gtk::Justification::Center)
            .css_classes(["dimmed"])
            .build();
        let stage = gtk::Stack::builder()
            .overflow(gtk::Overflow::Hidden)
            .css_classes(["card"])
            .build();
        stage.add_named(&picture, Some("video"));
        stage.add_named(&status, Some("status"));
        stage.update_property(&[gtk::accessible::Property::Label(&gettext("Camera preview"))]);
        let painter: Rc<RefCell<Option<glib::SourceId>>> = Rc::default();
        // Whether the shown state is "Camera is in use by the call".
        let blocked = Rc::new(Cell::new(false));
        let stop = {
            let (preview, painter) = (preview.clone(), painter.clone());
            move || {
                preview.stop();
                if let Some(source) = painter.borrow_mut().take() {
                    source.remove();
                }
            }
        };
        let start: Rc<dyn Fn()> = {
            let (calls, stage, status, stop, blocked) = (
                Rc::downgrade(self),
                stage.clone(),
                status.clone(),
                stop.clone(),
                blocked.clone(),
            );
            Rc::new(move || {
                stop();
                let Some(this) = calls.upgrade() else {
                    return;
                };
                stage.set_visible_child_name("status");
                blocked.set(this.in_call());
                if blocked.get() {
                    status.set_label(&camera_in_use());
                    return;
                }
                status.set_label(&starting_camera());
                preview.applied.set(None);
                preview.start(&this.camera());
                let (calls, preview, stage, status, picture) = (
                    calls.clone(),
                    preview.clone(),
                    stage.clone(),
                    status.clone(),
                    picture.clone(),
                );
                let source = glib::timeout_add_local(PREVIEW_TICK, move || {
                    if let Some(calls) = calls.upgrade() {
                        preview.sync(&calls);
                    }
                    if let Some(detail) = preview.failure() {
                        status.set_label(&tr!("Camera could not start: {detail}", detail = detail));
                        stage.set_visible_child_name("status");
                    } else if preview.background_failed() {
                        status.set_label(&background_failed_text());
                        stage.set_visible_child_name("status");
                    } else if let Some(texture) = preview.latest().and_then(texture) {
                        picture.set_paintable(Some(&texture));
                        stage.set_visible_child_name("video");
                    }
                    glib::ControlFlow::Continue
                });
                *painter.borrow_mut() = Some(source);
            })
        };
        {
            let start = start.clone();
            stage.connect_map(move |_| start());
        }
        stage.connect_unmap(move |_| stop());
        // A call starting takes the camera from the test, and the test takes it back after the
        // call while the page is still shown, as Rusty Teams' `sync_preview_block`.
        {
            let (calls, start, stage) = (
                Rc::downgrade(self),
                Rc::downgrade(&start),
                stage.downgrade(),
            );
            self.watch_calls(move || {
                let (Some(calls), Some(start), Some(stage)) =
                    (calls.upgrade(), start.upgrade(), stage.upgrade())
                else {
                    return false;
                };
                if stage.is_mapped() && blocked.get() != calls.in_call() {
                    start();
                }
                true
            });
        }
        stage.set_size_request(PREVIEW_NARROW.0, PREVIEW_NARROW.1);
        stage.set_halign(gtk::Align::Center);
        stage.set_margin_top(12);
        let widget = stage.clone();
        let restart = {
            let (stage, start) = (stage.clone(), start.clone());
            Rc::new(move || {
                if stage.is_mapped() {
                    start();
                }
            })
        };
        CameraTest {
            widget: widget.upcast(),
            restart,
            preview: test_preview,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(thread_id: &str, message_id: Option<&str>) -> MeetingTarget {
        MeetingTarget {
            thread_id: thread_id.to_owned(),
            message_id: message_id.map(str::to_owned),
            tenant_id: "tenant".to_owned(),
            organizer_id: "organizer".to_owned(),
            meeting_data: None,
        }
    }

    #[test]
    fn a_join_of_the_waiting_meeting_brings_it_forward_another_replaces_it() {
        let waiting = target("19:meeting_a@thread.v2", Some("1700000000000"));
        assert!(same_meeting(&waiting, &waiting.clone()));
        // Another meeting: a chat's own, or another channel post of the same channel.
        assert!(!same_meeting(
            &waiting,
            &target("19:meeting_b@thread.v2", Some("1700000000000"))
        ));
        assert!(!same_meeting(
            &waiting,
            &target("19:meeting_a@thread.v2", Some("1700000000999"))
        ));
        assert!(!same_meeting(
            &waiting,
            &target("19:meeting_a@thread.v2", None)
        ));
    }
}
