//! Calls in the UI: placing a call from a chat, the call window, incoming rings with their
//! notification and ringtone, and the saved microphone and speaker. One call at a time.

mod backgrounds;
mod captions;
mod health;
mod join;
pub mod model;
pub mod push_to_talk;
mod recording;
mod ring;
mod rooms;
mod second;
mod share_stage;
mod share_view;
mod timer;
mod transcript;
mod transfer;
pub mod window;

use std::cell::{Cell, RefCell};

use crate::backend::{Body, Command};
use crate::i18n::{gettext, tr};
use std::rc::Rc;
use std::time::{Duration, Instant};

use calling::{
    AcceptMode, DeviceChoice, EndReason, HoldState, IncomingRing, MicSettings, RingSignal,
    RingState,
};
use gtk::prelude::*;
use gtk::{gio, glib};

use self::model::{CallModel, Consult, ConsultTransfer};
use self::ring::RingWindow;
use self::second::{Calls, Switch};
pub use self::share_stage::ZoomStep;
use self::window::{CallWindow, HeldCall};
use crate::calls::sounds::{Player, Tone};
use crate::calls::{self, CAMERA_KEY, CallInfo, INPUT_KEY, OUTPUT_KEY, Running};
use crate::ui::Ctx;

/// Teams' texts.
fn not_callable() -> String {
    gettext("This chat cannot be called")
}

fn already_in_call() -> String {
    gettext("You're already in a call")
}

fn answer_failed() -> String {
    gettext("Could not answer the call")
}

fn call_missed() -> String {
    gettext("Call missed")
}

fn call_transferred() -> String {
    gettext("Call transferred")
}

fn transfer_failed() -> String {
    gettext("The transfer did not go through")
}

/// Teams answers a merge by itself. Without an answer the calls must not stay locked.
const MERGE_ANSWER_TIMEOUT: Duration = Duration::from_secs(30);
fn consult_ended() -> String {
    gettext("The consultation ended")
}
const RING_TICK: Duration = Duration::from_secs(1);
/// How long a group chat's call button waits to hear whether a call already runs there.
const RUNNING_CALL_WAIT: Duration = Duration::from_secs(5);

pub(crate) type Toast = Box<dyn Fn(&str)>;
/// Shows a toast the call UI built, so it can carry a button.
type ShowToast = Box<dyn Fn(adw::Toast)>;

/// Set until it is dropped, also with a lookup that is given up half way.
struct Pending<'a>(&'a Cell<bool>);

impl<'a> Pending<'a> {
    fn new(flag: &'a Cell<bool>) -> Pending<'a> {
        flag.set(true);
        Pending(flag)
    }
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

pub fn ring_notification_id(ring_id: u64) -> String {
    crate::paths::notification_id(&format!("ring-{ring_id}"))
}

struct Ring {
    ring: IncomingRing,
    state: RingState,
    window: Option<RingWindow>,
}

type Leftover = Box<dyn Fn(&str, &Body, Vec<crate::attachment::Attachment>)>;
type VoiceLeftover = Box<dyn Fn(&Rc<super::voice::Recorder>)>;

/// Live meeting lookups, one at a time. A channel change while one runs may come after the
/// answer was read, so it queues one more, as Rusty Teams' `refresh_live_meeting` (a burst of
/// changes queues one).
#[derive(Default)]
struct Lookups {
    running: bool,
    /// The channel to look up again once the running lookup ends.
    again: Option<String>,
}

impl Lookups {
    /// A lookup of `conversation_id` is wanted: true when it starts now, false when it waits
    /// for the running one.
    fn start(&mut self, conversation_id: &str) -> bool {
        if self.running {
            self.again = Some(conversation_id.to_owned());
            return false;
        }
        self.running = true;
        true
    }

    /// The running lookup ended: the channel to look up once more, if one changed meanwhile.
    fn finish(&mut self) -> Option<String> {
        self.running = false;
        self.again.take()
    }
}

/// The session's promise not to blank the screen or suspend: one while any call lasts, however
/// many calls there are (one on hold while you consult, an answer that ends another call).
#[derive(Default)]
struct Awake {
    /// GTK's cookie, 0 for none.
    cookie: Cell<u32>,
}

impl Awake {
    /// Takes the promise when the first call starts and gives it back when the last one ended.
    fn follow(&self, in_call: bool, inhibit: impl FnOnce() -> u32, release: impl FnOnce(u32)) {
        if in_call && self.cookie.get() == 0 {
            self.cookie.set(inhibit());
        } else if !in_call && self.cookie.get() != 0 {
            release(self.cookie.take());
        }
    }
}

pub struct CallUi {
    context: Ctx,
    app: adw::Application,
    current: RefCell<Option<Rc<CallWindow>>>,
    /// The call on hold while you consult the transfer target or are in another call.
    held: RefCell<Option<Rc<CallWindow>>>,
    /// What waits for the open call to be on hold.
    switch: RefCell<Option<Switch>>,
    /// The merge Teams has not answered yet, by its number in `merges`.
    merging: Cell<Option<u32>>,
    merges: Cell<u32>,
    /// Who left the call on hold during the merge, and the notice for it unless they came in.
    left_in_merge: RefCell<Option<(Option<String>, String)>>,
    quitting: Cell<bool>,
    rings: RefCell<Vec<Ring>>,
    ringtone: RefCell<Option<Player>>,
    /// The ringtone on the secondary ringer, with `ringtone`.
    second_ringtone: RefCell<Option<Player>>,
    /// The last one-shot tone, kept until the next one.
    tone: RefCell<Option<Player>>,
    ring_ticker: RefCell<Option<glib::SourceId>>,
    toast: RefCell<Option<ShowToast>>,
    /// Gives text left in a call's chat panel to the main window's chat when the call ends.
    leftover: RefCell<Option<Leftover>>,
    /// The same for its voice messages.
    voice_leftover: RefCell<Option<VoiceLeftover>>,
    /// Your home organization: a meeting of another one may not be recorded by you. Calls run
    /// on the home tenant, also while a guest org is open (Rusty Teams' `apply_recording_rights`).
    home_tenant: RefCell<Option<String>>,
    /// Meet now in a channel looks up the tenant, a group chat's call button the running call: a
    /// second click meanwhile does nothing.
    meet_now_pending: Cell<bool>,
    /// Pre-join windows and calls opened so far: a Meet Now lookup that ends after another one
    /// opened is dropped, as Rusty Teams' `(prejoin_count, call_count)`.
    staged: Cell<u64>,
    /// The pre-join window open now and its meeting: a join of that meeting brings it to the
    /// front, a join of another one replaces it.
    prejoin: RefCell<Option<(glib::WeakRef<adw::Window>, calling::MeetingTarget)>>,
    /// The live meeting lookups that anchor a Meet Now call: one at a time.
    anchoring: RefCell<Lookups>,
    /// The org's recording policy, read once per session.
    recording_policy: Cell<Option<teams_core::RecordingPolicy>>,
    /// The camera's background and effects, shared by the call, the pre-join screen and
    /// Preferences (`backgrounds.rs`).
    look: RefCell<backgrounds::Look>,
    look_revision: Cell<u64>,
    look_watchers: RefCell<Vec<Box<dyn Fn() -> bool>>>,
    /// Told when a call starts or ends (Preferences' camera test gives the camera to the call).
    call_watchers: RefCell<Vec<Box<dyn Fn() -> bool>>>,
    /// The background picker's thumbnails, decoded once (`backgrounds.rs`).
    thumbnails: RefCell<std::collections::HashMap<std::path::PathBuf, gtk::gdk::Texture>>,
    awake: Awake,
}

impl CallUi {
    pub fn new(app: &adw::Application, context: Ctx) -> Rc<CallUi> {
        Rc::new(CallUi {
            app: app.clone(),
            current: RefCell::default(),
            held: RefCell::default(),
            switch: RefCell::default(),
            merging: Cell::default(),
            merges: Cell::default(),
            left_in_merge: RefCell::default(),
            quitting: Cell::default(),
            rings: RefCell::default(),
            ringtone: RefCell::default(),
            second_ringtone: RefCell::default(),
            tone: RefCell::default(),
            ring_ticker: RefCell::default(),
            toast: RefCell::default(),
            leftover: RefCell::default(),
            voice_leftover: RefCell::default(),
            home_tenant: RefCell::default(),
            meet_now_pending: Cell::new(false),
            staged: Cell::new(0),
            prejoin: RefCell::default(),
            anchoring: RefCell::default(),
            recording_policy: Cell::default(),
            look: RefCell::new(backgrounds::Look::load(
                &context.backend.store,
                context.backend.demo_folder(),
            )),
            look_revision: Cell::default(),
            look_watchers: RefCell::default(),
            call_watchers: RefCell::default(),
            thumbnails: RefCell::default(),
            awake: Awake::default(),
            context,
        })
    }

    /// The org list (re)loaded: running calls check it too, not only those opened after.
    pub fn set_home_tenant(&self, tenant: Option<String>) {
        *self.home_tenant.borrow_mut() = tenant.clone();
        for slot in [&self.current, &self.held] {
            if let Some(call) = slot.borrow().as_ref() {
                call.set_own_tenant(tenant.clone());
            }
        }
    }

    /// Where call notices go: the main window's toasts.
    pub fn set_toast(&self, toast: impl Fn(adw::Toast) + 'static) {
        *self.toast.borrow_mut() = Some(Box::new(toast));
    }

    /// A call notice. That calls need a new sign-in offers Sign In where the sign-in window
    /// helps, as Rusty Teams' `raise_sign_in_notice` (#1160).
    pub(super) fn notice(&self, text: &str) {
        // Names and the server's words, as written.
        let toast = adw::Toast::builder().title(text).use_markup(false).build();
        if text == calls::launcher::sign_in_needed()
            && self.context.backend.calls.teams_asks_for_sign_in()
        {
            toast.set_button_label(Some(gettext("Sign In").as_str()));
            let backend = self.context.backend.clone();
            toast.connect_button_clicked(move |_| backend.send(Command::ShowSignIn));
        }
        if let Some(show) = self.toast.borrow().as_ref() {
            show(toast);
        }
    }

    fn store(&self) -> &store::Store {
        &self.context.backend.store
    }

    pub fn input(&self) -> DeviceChoice {
        calls::load_device(self.store(), INPUT_KEY)
    }

    pub fn output(&self) -> DeviceChoice {
        calls::load_device(self.store(), OUTPUT_KEY)
    }

    pub fn mic(&self) -> MicSettings {
        calls::load_mic(self.store())
    }

    pub fn camera(&self) -> DeviceChoice {
        calls::load_device(self.store(), CAMERA_KEY)
    }

    pub fn in_call(&self) -> bool {
        [&self.current, &self.held]
            .iter()
            .any(|call| call.borrow().as_ref().is_some_and(|call| !call.ended()))
    }

    /// Called whenever a call starts or ends until it returns false (its widget is gone).
    pub(crate) fn watch_calls(&self, watcher: impl Fn() -> bool + 'static) {
        self.call_watchers.borrow_mut().push(Box::new(watcher));
    }

    fn calls_changed(&self) {
        self.keep_awake(self.in_call());
        let mut watchers = std::mem::take(&mut *self.call_watchers.borrow_mut());
        watchers.retain(|watcher| watcher());
        let mut list = self.call_watchers.borrow_mut();
        watchers.append(&mut list);
        *list = watchers;
    }

    /// Nobody touches mouse or keys while listening: the screen stays on and the computer awake.
    fn keep_awake(&self, in_call: bool) {
        self.awake.follow(
            in_call,
            || {
                self.app.inhibit(
                    // No window: on Wayland the screen would be kept on only while that window
                    // is visible, not while it is minimized or its call on hold.
                    None::<&gtk::Window>,
                    gtk::ApplicationInhibitFlags::IDLE | gtk::ApplicationInhibitFlags::SUSPEND,
                    Some(&gettext("A call is in progress")),
                )
            },
            |cookie| self.app.uninhibit(cookie),
        );
    }

    /// The app quits, whether or not Teams answered the hang-up yet.
    pub fn shutdown(&self) {
        self.keep_awake(false);
    }

    pub fn present(&self) {
        if let Some(call) = self.current.borrow().as_ref() {
            call.window.present();
        }
    }

    pub fn hang_up(&self) {
        if let Some(call) = self.current.borrow().as_ref() {
            call.hang_up();
        }
    }

    /// Ends the call and the one on hold, as quitting does.
    pub fn hang_up_all(&self) {
        // Nothing may connect any more, also not an answer on its way.
        self.quitting.set(true);
        self.switch.borrow_mut().take();
        let held = self.held.borrow_mut().take();
        if let Some(held) = held {
            // Closing the hidden window leaves its call.
            held.window.close();
        }
        if let Some(current) = self.current.borrow().as_ref() {
            current.end_consult();
            current.hang_up();
        }
        // The held call's end is not told any more. Nothing changes while the current one runs.
        self.calls_changed();
    }

    pub fn toggle_mute(&self) {
        if let Some(call) = self.current.borrow().as_ref() {
            call.toggle_mute();
        }
    }

    pub fn toggle_camera(&self) {
        if let Some(call) = self.current.borrow().as_ref() {
            call.toggle_camera();
        }
    }

    /// Ctrl+Space went down in a Conflux window: true when a call took the keys.
    pub fn press_push_to_talk(&self) -> bool {
        self.current
            .borrow()
            .as_ref()
            .is_some_and(|call| call.press_push_to_talk())
    }

    pub fn release_push_to_talk(&self) {
        if let Some(call) = self.current.borrow().as_ref() {
            call.release_push_to_talk();
        }
    }

    pub fn set_leftover(
        &self,
        keep: impl Fn(&str, &Body, Vec<crate::attachment::Attachment>) + 'static,
    ) {
        *self.leftover.borrow_mut() = Some(Box::new(keep));
    }

    /// Text and files left in an ended call's chat panel, for the main window's chat.
    pub fn keep_unsent(
        &self,
        conversation_id: &str,
        body: &Body,
        files: Vec<crate::attachment::Attachment>,
    ) {
        if let Some(keep) = self.leftover.borrow().as_ref() {
            keep(conversation_id, body, files);
        }
    }

    pub fn set_voice_leftover(&self, keep: impl Fn(&Rc<super::voice::Recorder>) + 'static) {
        *self.voice_leftover.borrow_mut() = Some(Box::new(keep));
    }

    /// Voice messages an ended call's chat panel did not send, for the main window's chat.
    pub fn keep_voice(&self, recorder: &Rc<super::voice::Recorder>) {
        if let Some(keep) = self.voice_leftover.borrow().as_ref() {
            keep(recorder);
        }
    }

    /// The chat the current call's panel holds.
    pub fn panel_chat(&self) -> Option<String> {
        self.current.borrow().as_ref()?.panel_chat()
    }

    /// That chat is open in the panel of the active call window.
    pub fn showing_chat(&self, conversation_id: &str) -> bool {
        self.current
            .borrow()
            .as_ref()
            .is_some_and(|call| call.showing_chat(conversation_id))
    }

    pub fn set_chat_typing(&self, label: Option<&str>) {
        if let Some(call) = self.current.borrow().as_ref() {
            call.set_chat_typing(label);
        }
    }

    /// A failed message from the call's chat panel goes back there; false otherwise.
    pub fn restore_unsent(
        &self,
        conversation_id: &str,
        body: &Body,
        files: Vec<crate::attachment::Attachment>,
        error: &str,
    ) -> bool {
        let current = self.current.borrow().clone();
        current.is_some_and(|call| call.restore_unsent(conversation_id, body, files, error))
    }

    /// Messages changed: the call's Chat panel shows them when they are its chat's.
    pub fn chat_changed(self: &Rc<Self>, conversation_id: &str) {
        if let Some(call) = self.current.borrow().as_ref() {
            call.chat_changed(conversation_id);
        }
        self.anchor_started_meeting(conversation_id);
    }

    /// A Meet Now call, or one held, still without its channel post: the channel changed, so
    /// Teams' live meeting may name the "Meeting started" post now (Rusty Teams' refresh on a
    /// thread change). One lookup at a time; a change meanwhile looks up once more after it,
    /// when a call still waits for its post.
    fn anchor_started_meeting(self: &Rc<Self>, conversation_id: &str) {
        let waiting = [&self.current, &self.held].iter().any(|call| {
            call.borrow()
                .as_ref()
                .is_some_and(|call| call.awaits_post(conversation_id))
        });
        if !waiting || !self.anchoring.borrow_mut().start(conversation_id) {
            return;
        }
        let (this, conversation_id) = (self.clone(), conversation_id.to_owned());
        glib::spawn_future_local(async move {
            let meeting = this
                .context
                .backend
                .calls
                .live_meeting(&conversation_id)
                .await;
            let again = this.anchoring.borrow_mut().finish();
            if let Ok(Some(meeting)) = meeting {
                for call in [&this.current, &this.held] {
                    if let Some(call) = call.borrow().as_ref() {
                        call.anchor_started_meeting(&meeting);
                    }
                }
            }
            if let Some(again) = again {
                this.anchor_started_meeting(&again);
            }
        });
    }

    /// Whether a call's Chat panel shows this conversation.
    pub fn shows_chat(&self, conversation_id: &str) -> bool {
        [&self.current, &self.held].into_iter().any(|call| {
            let call = call.borrow();
            call.as_ref()
                .is_some_and(|call| call.shows_chat(conversation_id))
        })
    }

    /// Something was pinned in a Chat panel's conversation.
    pub fn read_pins(&self) {
        for call in [&self.current, &self.held] {
            if let Some(call) = call.borrow().as_ref() {
                call.read_pins();
            }
        }
    }

    /// Messages were saved or pinned, or no longer are.
    pub fn marks_changed(&self) {
        for call in [&self.current, &self.held] {
            if let Some(call) = call.borrow().as_ref() {
                call.marks_changed();
            }
        }
    }

    pub fn redraw_chat(&self) {
        if let Some(call) = self.current.borrow().as_ref() {
            call.redraw_chat();
        }
    }

    /// GNOME's clock went from 24 to 12 hours or back: the Chat panels show the times anew.
    pub fn clock_changed(&self) {
        for slot in [&self.current, &self.held] {
            if let Some(call) = slot.borrow().as_ref() {
                call.clock_changed();
            }
        }
    }

    pub fn toggle_hand(&self) {
        if let Some(call) = self.current.borrow().as_ref() {
            call.toggle_hand();
        }
    }

    pub fn toggle_share(&self) {
        if let Some(call) = self.current.borrow().as_ref() {
            call.toggle_share();
        }
    }

    pub fn toggle_captions(&self) {
        if let Some(call) = self.current.borrow().as_ref() {
            call.toggle_captions();
        }
    }

    pub fn zoom_share(&self, step: ZoomStep) {
        if let Some(call) = self.current.borrow().as_ref() {
            call.zoom_share(step);
        }
    }

    /// The ring the keyboard answers: the newest one.
    pub fn latest_ring(&self) -> Option<u64> {
        self.rings.borrow().last().map(|entry| entry.ring.ring_id)
    }

    /// Ctrl+Shift+A answers with video, where the ring is a video call.
    pub fn latest_video_ring(&self) -> Option<u64> {
        self.rings
            .borrow()
            .last()
            .filter(|entry| entry.ring.video)
            .map(|entry| entry.ring.ring_id)
    }

    /// Where the chat's call buttons lead ([`calls::chat_call`]); the Echo chat's to the test
    /// call. `None` when nothing is to be done. Dropped before it is done, nobody is called.
    pub async fn look_up_chat(
        self: &Rc<Self>,
        conversation_id: &str,
        video: bool,
    ) -> Option<(calls::Place, CallInfo)> {
        let chat = self.store().chat(conversation_id).ok().flatten();
        let me = self.context.me();
        let camera_on = calls::meeting::JoinOptions::load(self.store()).camera_on;
        let info = chat.and_then(|chat| calls::chat_call(&chat, me.as_deref(), video, camera_on));
        let Some(info) = info else {
            self.notice(&not_callable());
            return None;
        };
        match self.look_up(&info, false).await {
            Ok(place) => place.map(|place| (place, info)),
            Err(notice) => {
                self.notice(&notice);
                None
            }
        }
    }

    /// Where a chat's call leads, also again from the end page (`again`): a group chat's waits
    /// for Teams to say whether a call runs there (Rusty Teams' `start_chat_call`). `None` when
    /// another call or lookup is on. The error is the notice to show, and nobody is rung then.
    pub(super) async fn look_up(
        self: &Rc<Self>,
        info: &CallInfo,
        again: bool,
    ) -> Result<Option<calls::Place>, String> {
        if self.in_call() {
            self.present();
            return Ok(None);
        }
        if info.kind != calls::CallKind::Group {
            return Ok(Some(calls::Place::Start(info.clone())));
        }
        let chat_id = info.conversation_id.as_deref().ok_or_else(not_callable)?;
        let Some(running) = self.running_call(chat_id).await else {
            return Ok(None);
        };
        calls::place_group_call(info.clone(), again, running).map(Some)
    }

    /// Whether a call runs in a chat or channel; no answer in time is an error. `None` when
    /// another lookup is on or a call or pre-join opened meanwhile: that one wins, also when the
    /// call already ended.
    pub(super) async fn running_call(&self, chat_id: &str) -> Option<Result<Running, String>> {
        if self.meet_now_pending.get() {
            return None;
        }
        let generation = self.staged.get();
        let backend = &self.context.backend.calls;
        let running = {
            let _pending = Pending::new(&self.meet_now_pending);
            glib::future_with_timeout(RUNNING_CALL_WAIT, async {
                backend.ready().await?;
                backend.running_meeting(chat_id).await
            })
            .await
        };
        let same = !self.in_call() && self.staged.get() == generation;
        same.then(|| running.unwrap_or_else(|_| Err(calls::lookup_failed())))
    }

    pub fn place(self: &Rc<Self>, place: calls::Place, info: &CallInfo) {
        match place {
            calls::Place::Join(target) => self.prejoin(
                target,
                info.title.clone(),
                info.conversation_id.clone(),
                None,
            ),
            calls::Place::Start(info) => self.start(info),
        }
    }

    pub fn test_call(self: &Rc<Self>) {
        self.start(CallInfo::test());
    }

    /// Places a call. With a call running, its window comes to the front instead.
    pub fn start(self: &Rc<Self>, info: CallInfo) {
        if self.in_call() {
            self.present();
            return;
        }
        let handle = self.context.backend.calls.start(&info);
        self.open(info, handle);
    }

    fn open(self: &Rc<Self>, info: CallInfo, handle: calling::CallHandle) {
        let mic = self.mic();
        let (input, output, camera) = (self.input(), self.output(), self.camera());
        if camera != DeviceChoice::SystemDefault {
            let _ = handle
                .commands
                .send(calling::CallCommand::SelectCamera(camera.clone()));
        }
        // The saved devices and microphone settings apply from the start, as in Rusty Teams.
        if input != DeviceChoice::SystemDefault {
            let _ = handle
                .commands
                .send(calling::CallCommand::SelectInput(input.clone()));
        }
        if output != DeviceChoice::SystemDefault {
            let _ = handle
                .commands
                .send(calling::CallCommand::SelectOutput(output.clone()));
        }
        if mic != MicSettings::default() {
            let _ = handle
                .commands
                .send(calling::CallCommand::SetMicSettings(mic));
        }
        // The saved background and effects, from the start (Rusty Teams' `start_call`); the
        // engine keeps the camera covered until the background is ready.
        let _ = handle.commands.send(calling::CallCommand::SetBackground(
            self.background_choice(),
        ));
        let _ = handle
            .commands
            .send(calling::CallCommand::SetCameraEffects(self.look().effects));
        self.refresh_backgrounds();
        // You organize the meeting you join when its link names you its organizer, as Rusty
        // Teams' `join_resolved_meeting`.
        let join_organizer = info
            .meeting
            .as_ref()
            .zip(self.context.me())
            .is_some_and(|(target, me)| me.eq_ignore_ascii_case(&target.organizer_id));
        let mut model = CallModel::new(info, input, output, mic, camera);
        model.join_organizer = join_organizer;
        model.own_tenant = self.home_tenant.borrow().clone();
        let window = CallWindow::new(
            &self.app,
            self.context.clone(),
            Rc::downgrade(self),
            model,
            handle,
        );
        window.window.present();
        self.staged.set(self.staged.get() + 1);
        self.apply_recording_policy(&window);
        if let Some(old) = self.current.replace(Some(window)) {
            old.window.close();
        }
        self.calls_changed();
    }

    /// Who may record follows the org's policy, read when the first call starts.
    fn apply_recording_policy(self: &Rc<Self>, window: &Rc<CallWindow>) {
        if let Some(policy) = self.recording_policy.get() {
            window.set_recording_policy(policy);
            return;
        }
        let (this, window) = (Rc::downgrade(self), Rc::downgrade(window));
        let backend = self.context.backend.clone();
        glib::spawn_future_local(async move {
            let Some(policy) = backend.recording_policy().await else {
                return;
            };
            if let Some(this) = this.upgrade() {
                this.recording_policy.set(Some(policy));
            }
            if let Some(window) = window.upgrade() {
                window.set_recording_policy(policy);
            }
        });
    }

    /// Joins the breakout room, or the main meeting again: muted, as the engine joins every
    /// meeting and as Rusty Teams does here. Other people hear you there.
    fn follow(self: &Rc<Self>, moving: calls::Moving) {
        if self.running().is_some() {
            return;
        }
        let title = moving.info.shown_title();
        // Not `start`: a call may wait on hold, and does so on.
        let handle = self.context.backend.calls.start(&moving.info);
        self.open(moving.info, handle);
        self.refresh_held();
        if let Some(call) = self.current.borrow().as_ref() {
            // Said in the new window: the old one is gone.
            call.notice(&match &moving.main {
                Some(_) => tr!("Moving you to {room}", room = title),
                None => gettext("Moving you back to the main meeting"),
            });
            call.set_main_meeting(moving.main);
        }
    }

    /// Demo only: the organizer opens a breakout room, or closes the one you are in. For the
    /// meeting on hold, if there is one.
    pub fn demo_breakout(&self) {
        let held = self.held.borrow().clone();
        let meeting = held.filter(|held| held.model().info.kind == calls::CallKind::Meeting);
        let call = meeting.or_else(|| self.current.borrow().clone());
        if let Some(call) = call {
            call.demo_breakout();
        }
    }

    /// A call window says its call ended.
    pub(super) fn call_ended(self: &Rc<Self>, window: &Rc<CallWindow>, reason: &EndReason) {
        if let EndReason::Failed(text) = reason {
            self.notice(text);
        }
        self.calls_changed();
        let output = window.model().output.clone();
        let moving = window.model().moving.clone();
        if moving.is_none() && !matches!(reason, EndReason::Cancelled) {
            *self.tone.borrow_mut() = Player::play(Tone::CallEnded, &output);
        }
        let is = |slot: &RefCell<Option<Rc<CallWindow>>>| {
            slot.borrow()
                .as_ref()
                .is_some_and(|call| Rc::ptr_eq(call, window))
        };
        if is(&self.held) {
            // The held call is gone: transferred, merged, left, or the other side hung up.
            self.held.borrow_mut().take();
            // Merged, they can leave this call before Teams says that it worked.
            let merging = self.merging.get().is_some();
            if merging {
                let model = window.model();
                let name = model.info.shown_title();
                self.left_in_merge.replace(Some((
                    model.peer().map(|tile| tile.mri),
                    tr!("{name} hung up", name = name),
                )));
            }
            let consult = self
                .current
                .borrow()
                .as_ref()
                .and_then(|call| call.consult());
            if let Some(current) = self.current.borrow().as_ref()
                && let Some(consult) = consult
            {
                if consult.transfer != ConsultTransfer::Done && !merging {
                    current.notice(&tr!("{name} hung up", name = consult.held_name));
                }
                current.end_consult();
            } else if !merging && !window.model().leaving {
                let name = window.model().info.shown_title();
                let direct = window.model().info.kind == calls::CallKind::Direct;
                if let Some(current) = self.current.borrow().as_ref() {
                    current.notice(&if direct {
                        tr!("{name} hung up", name = name)
                    } else {
                        tr!("{name} ended", name = name)
                    });
                }
            }
            self.refresh_held();
            return;
        }
        let consult = window.consult();
        let waiting = if is(&self.current) {
            self.merging.take();
            self.left_in_merge.borrow_mut().take();
            // A hold is not needed any more. An answer on its way looks at the calls itself.
            self.switch
                .borrow_mut()
                .take_if(|switch| *switch != Switch::Answering)
        } else {
            None
        };
        let consulted = consult.is_some();
        let transferred = consult.is_some_and(|consult| consult.transfer == ConsultTransfer::Done);
        if is(&self.current) && !transferred && moving.is_none() {
            // Back to the held call, if there is one.
            let held = self.held.borrow_mut().take();
            if let Some(held) = held {
                self.bring_back(&held);
                if consulted {
                    held.notice(&consult_ended());
                }
            }
        }
        if let Some(Switch::Answer { ring_id, mode, .. }) = waiting {
            // Accepted just before this call ended.
            let this = self.clone();
            glib::idle_add_local_once(move || this.accept(ring_id, mode));
        }
        if let Some(moving) = moving {
            // Once this window has finished closing.
            let this = self.clone();
            glib::idle_add_local_once(move || this.follow(moving));
        }
        // Keep the window object while its end page is up; it goes with the next call.
    }

    // Transfer.

    /// "Transfer…": the people of your 1:1 chats, without the person in the call.
    pub(super) fn open_transfer(self: &Rc<Self>, window: &Rc<CallWindow>) {
        if !self.may_transfer(window) {
            return;
        }
        let peer = window.model().peer().map(|tile| tile.mri);
        let chats = self.store().recent_chats(500).unwrap_or_default();
        let me = self.context.me();
        let candidates = calls::transfer_candidates(&chats, me.as_deref(), peer.as_deref());
        let this = Rc::downgrade(self);
        let call = Rc::downgrade(window);
        transfer::show(&window.window, &self.context, candidates, move |choice| {
            let (Some(this), Some(call)) = (this.upgrade(), call.upgrade()) else {
                return;
            };
            match choice {
                transfer::Choice::Now(_) if !this.may_transfer(&call) => {
                    call.notice(&transfer_failed());
                }
                transfer::Choice::Now(candidate) => {
                    call.notice(&tr!(
                        "Transferring to {name}…",
                        name = candidate.person.name,
                    ));
                    call.send(calling::CallCommand::Transfer {
                        target: calling::Callee {
                            mri: candidate.person.mri,
                            display_name: candidate.person.name,
                        },
                        replaces: None,
                    });
                }
                transfer::Choice::ConsultFirst(candidate) => this.consult_first(&call, candidate),
            }
        });
    }

    /// Only the open call, with no other one on hold or about to be.
    fn may_transfer(&self, window: &Rc<CallWindow>) -> bool {
        window.model().can_transfer()
            && self.is_current(window)
            && self.held.borrow().is_none()
            && !self.switching()
    }

    /// Teams may move a call to a breakout room or back only while it is the open one: a call on
    /// hold would come out of it, or be lost.
    pub(super) fn may_move(&self, window: &Rc<CallWindow>) -> bool {
        self.is_current(window) && !self.switching()
    }

    /// Puts the call on hold and calls the transfer target.
    fn consult_first(self: &Rc<Self>, call: &Rc<CallWindow>, candidate: calls::TransferCandidate) {
        let held_name = call
            .model()
            .peer()
            .map(|tile| tile.name)
            .unwrap_or_else(|| call.model().info.shown_title());
        // The dialog may have been open for a while.
        if !self.may_transfer(call) {
            return call.notice(&transfer_failed());
        }
        call.send(calling::CallCommand::Hold(true));
        self.park(call);
        let info = calls::consult_info(&candidate);
        let handle = self.context.backend.calls.start_consult(&info);
        self.open(info, handle);
        if let Some(current) = self.current.borrow().as_ref() {
            current.set_consult(Consult::new(candidate.person, held_name));
        }
        self.refresh_held();
    }

    /// The consult bar's Transfer: the held call goes to the person you consulted.
    pub(super) fn consult_transfer(&self) {
        if self.merging.get().is_some() {
            return;
        }
        let current = self.current.borrow().clone();
        let held = self.held.borrow().clone();
        let (Some(current), Some(held)) = (current, held) else {
            return;
        };
        let Some(consult) = current.consult() else {
            return;
        };
        if !consult.ready_to_transfer(&current.model()) {
            return;
        }
        current.update_consult(|consult| consult.transfer = ConsultTransfer::Pending);
        held.send(calling::CallCommand::Transfer {
            target: calling::Callee {
                mri: consult.target.mri,
                display_name: consult.target.name,
            },
            replaces: consult.replacement,
        });
    }

    /// "Resume <name>": ends the consult call and takes the held one off hold.
    pub(super) fn consult_resume(&self) {
        if self.merging.get().is_some() {
            return;
        }
        if let Some(held) = self.held.borrow().as_ref() {
            held.send(calling::CallCommand::Hold(false));
        }
        if let Some(current) = self.current.borrow().as_ref() {
            current.hang_up();
        }
    }

    /// Teams answered a transfer.
    pub(super) fn transfer_result(&self, window: &CallWindow, succeeded: bool) {
        let from_held = self
            .held
            .borrow()
            .as_ref()
            .is_some_and(|held| std::ptr::eq(held.as_ref(), window));
        if !from_held {
            // A blind transfer: on success the engine ends the call.
            if succeeded {
                self.notice(&call_transferred());
            } else {
                window.notice(&transfer_failed());
            }
            return;
        }
        let Some(current) = self.current.borrow().clone() else {
            return;
        };
        if succeeded {
            let target = current.consult().map(|consult| consult.target.name);
            current.update_consult(|consult| consult.transfer = ConsultTransfer::Done);
            current.hang_up();
            self.notice(&match target {
                Some(name) => tr!("Call transferred to {name}", name = name),
                None => call_transferred(),
            });
        } else {
            current.update_consult(|consult| consult.transfer = ConsultTransfer::Idle);
            current.notice(&transfer_failed());
        }
    }

    pub fn set_input(&self, choice: DeviceChoice) {
        calls::save_device(self.store(), INPUT_KEY, &choice);
        if let Some(call) = self.current.borrow().as_ref() {
            call.select_input(choice);
        }
    }

    pub fn second_ringer(&self) -> Option<calls::ringer::SecondRinger> {
        calls::ringer::load(self.store())
    }

    pub fn set_second_ringer(&self, ringer: Option<&calls::ringer::SecondRinger>) {
        calls::ringer::save(self.store(), ringer);
    }

    pub fn set_output(&self, choice: DeviceChoice) {
        calls::save_device(self.store(), OUTPUT_KEY, &choice);
        if let Some(call) = self.current.borrow().as_ref() {
            call.select_output(choice);
        }
    }

    pub fn set_camera(&self, choice: DeviceChoice) {
        calls::save_device(self.store(), CAMERA_KEY, &choice);
        self.context
            .backend
            .calls
            .set_default_camera(choice.clone());
        if let Some(call) = self.current.borrow().as_ref() {
            call.select_camera(choice);
        }
    }

    pub fn set_mic(&self, settings: MicSettings) {
        calls::save_mic(self.store(), settings);
        self.context.backend.calls.set_default_mic(settings);
        if let Some(call) = self.current.borrow().as_ref() {
            call.set_mic(settings);
        }
    }

    // Rings.

    pub fn on_ring(self: &Rc<Self>, ring: IncomingRing) {
        if self
            .rings
            .borrow()
            .iter()
            .any(|known| known.ring.ring_id == ring.ring_id)
        {
            return;
        }
        let ring_id = ring.ring_id;
        let info = CallInfo::incoming(&ring);
        let subtitle = ring::subtitle(&ring);
        let notification = gio::Notification::new(&info.shown_title());
        notification.set_body(Some(&subtitle));
        notification.set_priority(gio::NotificationPriority::Urgent);
        notification
            .set_default_action_and_target_value("app.show-ring", Some(&ring_id.to_variant()));
        notification.add_button_with_target_value(
            &gettext("Decline"),
            "app.decline-call",
            Some(&ring_id.to_variant()),
        );
        notification.add_button_with_target_value(
            &ring::accept_label(&ring),
            "app.accept-call",
            Some(&ring_id.to_variant()),
        );
        if ring.video {
            notification.add_button_with_target_value(
                &ring::accept_video(),
                "app.accept-video-call",
                Some(&ring_id.to_variant()),
            );
        }
        self.app
            .send_notification(Some(&ring_notification_id(ring_id)), &notification);
        let window = self
            .app
            .active_window()
            .map(|_| RingWindow::new(&self.app, &self.context, &ring));
        self.rings.borrow_mut().push(Ring {
            ring,
            state: RingState::start(Instant::now()),
            window,
        });
        if self.ringtone.borrow().is_none() {
            let output = self.output();
            *self.ringtone.borrow_mut() = Player::play(Tone::Ringtone, &output);
            if let Some(ringer) = calls::ringer::load(self.store()) {
                let weak = Rc::downgrade(self);
                Player::ring_also(ringer, output, move |player| {
                    // Only while it still rings: an answer or a hang-up may have come first.
                    if let Some(calls) = weak.upgrade()
                        && !calls.rings.borrow().is_empty()
                    {
                        *calls.second_ringtone.borrow_mut() = Some(player);
                    }
                });
            }
        }
        self.start_ring_ticker();
    }

    /// The notification was clicked: show the ring window.
    pub fn show_ring(self: &Rc<Self>, ring_id: u64) {
        let mut rings = self.rings.borrow_mut();
        let Some(entry) = rings.iter_mut().find(|entry| entry.ring.ring_id == ring_id) else {
            return;
        };
        match &entry.window {
            Some(window) => window.window.present(),
            None => entry.window = Some(RingWindow::new(&self.app, &self.context, &entry.ring)),
        }
    }

    fn start_ring_ticker(self: &Rc<Self>) {
        if self.ring_ticker.borrow().is_some() {
            return;
        }
        let weak = Rc::downgrade(self);
        let source = glib::timeout_add_local(RING_TICK, move || {
            let Some(this) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let expired: Vec<u64> = this
                .rings
                .borrow()
                .iter()
                .filter(|entry| {
                    !entry
                        .state
                        .next(RingSignal::Tick, Instant::now())
                        .is_ringing()
                })
                .map(|entry| entry.ring.ring_id)
                .collect();
            for ring_id in expired {
                this.signal(ring_id, RingSignal::Tick);
            }
            if this.rings.borrow().is_empty() {
                this.ring_ticker.borrow_mut().take();
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        });
        *self.ring_ticker.borrow_mut() = Some(source);
    }

    /// Moves a ring on; when it stops ringing, its window, notification and tone go away.
    fn signal(&self, ring_id: u64, signal: RingSignal) -> Option<IncomingRing> {
        let mut rings = self.rings.borrow_mut();
        let index = rings
            .iter()
            .position(|entry| entry.ring.ring_id == ring_id)?;
        let state = rings[index].state.next(signal, Instant::now());
        if state.is_ringing() {
            rings[index].state = state;
            return None;
        }
        let entry = rings.remove(index);
        let empty = rings.is_empty();
        drop(rings);
        if let Some(window) = &entry.window {
            window.window.close();
        }
        self.app
            .withdraw_notification(&ring_notification_id(ring_id));
        if empty {
            self.ringtone.borrow_mut().take();
            self.second_ringtone.borrow_mut().take();
        }
        if state.is_missed() {
            let notification = gio::Notification::new(&call_missed());
            notification.set_body(Some(&entry.ring.caller.display_name));
            if let Some(thread) = &entry.ring.thread_id {
                notification.set_default_action_and_target_value(
                    "app.open-conversation",
                    Some(&thread.to_variant()),
                );
            }
            self.app
                .send_notification(Some(&ring_notification_id(ring_id)), &notification);
        }
        Some(entry.ring)
    }

    pub fn on_ring_ended(&self, ring_id: u64, kind: calling::EndKind) {
        self.signal(ring_id, RingSignal::Remote(kind));
    }

    /// Answers a ringing call. A connected call goes on hold for it; while another one is in the
    /// way, the call keeps ringing.
    pub fn accept(self: &Rc<Self>, ring_id: u64, mode: AcceptMode) {
        let rings = |entry: &Ring| entry.ring.ring_id == ring_id;
        if !self.rings.borrow().iter().any(rings) {
            return;
        }
        let switch = *self.switch.borrow();
        if matches!(switch, Some(Switch::Answer { ring_id: answered, .. }) if answered == ring_id) {
            return;
        }
        let running = self.running();
        let Some(running) = running else {
            if switch.is_some() {
                return self.refuse_second_call(ring_id);
            }
            if let Some(ring) = self.signal(ring_id, RingSignal::Accept) {
                self.answer(ring, mode, None);
            }
            return;
        };
        if !self.with_calls(|calls| calls.can_answer()).unwrap_or(false) {
            return self.refuse_second_call(ring_id);
        }
        let hold_is_ours = running.model().hold != HoldState::Local;
        self.hold_for(
            &running,
            Switch::Answer {
                ring_id,
                mode,
                hold_is_ours,
            },
        );
    }

    /// The call that goes on, not one whose end page is still up.
    fn running(&self) -> Option<Rc<CallWindow>> {
        self.current.borrow().clone().filter(|call| !call.ended())
    }

    fn with_calls<R>(&self, decide: impl FnOnce(&Calls) -> R) -> Option<R> {
        let open = self.current.borrow().clone()?;
        let held = self.held.borrow().clone();
        let consult = open.consult();
        let open = open.model();
        let held = held.as_ref().map(|held| held.model());
        Some(decide(&Calls {
            open: &open,
            held: held.as_deref(),
            consult: consult.as_ref(),
            switching: self.switch.borrow().is_some(),
            merging: self.merging.get().is_some(),
        }))
    }

    /// Two calls are the most, and a call that is not connected cannot wait on hold.
    fn refuse_second_call(self: &Rc<Self>, ring_id: u64) {
        match self.running() {
            Some(running) => {
                running.notice(&already_in_call());
                running.window.present();
            }
            None => self.notice(&already_in_call()),
        }
        // Answered from a notification, which is gone now: its window keeps ringing.
        self.show_ring(ring_id);
    }

    fn hold_for(&self, running: &Rc<CallWindow>, switch: Switch) {
        running.release_push_to_talk();
        *self.switch.borrow_mut() = Some(switch);
        // Also when it shows as held: a Resume can still be on its way.
        running.send(calling::CallCommand::HoldForSwitch);
        self.refresh_held();
    }

    /// The open call is silent now, so the other one may use the microphone.
    pub(super) fn held_for_switch(self: &Rc<Self>, window: &Rc<CallWindow>) {
        if !self.is_current(window) {
            return;
        }
        let release = |ours: bool| {
            if ours {
                window.send(calling::CallCommand::Hold(false));
            }
        };
        let switch = self.switch.borrow_mut().take();
        match switch {
            Some(Switch::Answer {
                ring_id,
                mode,
                hold_is_ours,
            }) => match self.signal(ring_id, RingSignal::Accept) {
                Some(ring) => self.answer(ring, mode, Some((window.clone(), hold_is_ours))),
                // The caller gave up in the meantime.
                None => release(hold_is_ours),
            },
            Some(Switch::Resume { hold_is_ours }) => {
                let held = self.held.borrow_mut().take();
                match held {
                    Some(held) => {
                        self.park(window);
                        self.bring_back(&held);
                        held.send(calling::CallCommand::Hold(false));
                    }
                    None => release(hold_is_ours),
                }
            }
            other => *self.switch.borrow_mut() = other,
        }
        self.refresh_held();
    }

    /// Connects an accepted call, beside the call `waits` holds (and whether that hold is ours).
    fn answer(
        self: &Rc<Self>,
        ring: IncomingRing,
        mode: AcceptMode,
        waits: Option<(Rc<CallWindow>, bool)>,
    ) {
        let info = CallInfo {
            video: mode == AcceptMode::Video,
            ..CallInfo::incoming(&ring)
        };
        *self.switch.borrow_mut() = Some(Switch::Answering);
        let calls = self.context.backend.calls.clone();
        let this = self.clone();
        glib::spawn_future_local(async move {
            let handle = calls
                .accept(ring.ring_id, info.clone(), mode, waits.is_some())
                .await;
            this.switch.borrow_mut().take();
            // The call that waits, unless it ended by itself.
            let waiting = waits
                .as_ref()
                .filter(|(call, _)| this.is_current(call) && !call.ended());
            // Another call may have begun, or the hold been taken back.
            let clear = match waiting {
                _ if this.quitting.get() => false,
                Some((call, _)) => {
                    this.held.borrow().is_none() && call.model().hold == HoldState::Local
                }
                None => !this.in_call(),
            };
            match handle {
                Some(handle) if clear => {
                    if let Some((call, _)) = waiting {
                        this.park(call);
                    }
                    this.open(info, handle);
                    this.refresh_held();
                    return;
                }
                Some(handle) => {
                    let _ = handle.commands.send(calling::CallCommand::Hangup);
                }
                None => match waiting {
                    Some((call, _)) => call.notice(&answer_failed()),
                    None => this.notice(&answer_failed()),
                },
            }
            if let Some((call, true)) = waiting {
                call.send(calling::CallCommand::Hold(false));
            }
            this.refresh_held();
        });
    }

    fn is_current(&self, window: &Rc<CallWindow>) -> bool {
        let current = self.current.borrow();
        current
            .as_ref()
            .is_some_and(|call| Rc::ptr_eq(call, window))
    }

    /// The open call waits on hold, out of sight.
    fn park(&self, call: &Rc<CallWindow>) {
        // A popped-out share would stay on screen without its call.
        call.bring_back_share();
        call.window.set_visible(false);
        self.current.borrow_mut().take();
        *self.held.borrow_mut() = Some(call.clone());
    }

    /// The call on hold is the open one again. It stays on hold until someone resumes it: the
    /// microphone never opens by itself.
    fn bring_back(&self, held: &Rc<CallWindow>) {
        held.set_held(None);
        self.current.replace(Some(held.clone()));
        held.window.present();
        // What was picked during the other call reached only that one.
        let (input, output, camera) = (self.input(), self.output(), self.camera());
        let mic = self.mic();
        let (old_input, old_output, old_camera, old_mic) = {
            let model = held.model();
            (
                model.input.clone(),
                model.output.clone(),
                model.camera.clone(),
                model.mic,
            )
        };
        if input != old_input {
            held.select_input(input);
        }
        if output != old_output {
            held.select_output(output);
        }
        if camera != old_camera {
            held.select_camera(camera);
        }
        if mic != old_mic {
            held.set_mic(mic);
        }
    }

    /// Resume in the bar: the open call goes on hold and the other one comes back.
    pub(super) fn resume_held(&self) {
        if !self.with_calls(|calls| calls.can_resume()).unwrap_or(false) {
            return;
        }
        if let Some(running) = self.running() {
            let hold_is_ours = running.model().hold != HoldState::Local;
            self.hold_for(&running, Switch::Resume { hold_is_ours });
        }
    }

    /// Leave in the bar: ends the call on hold.
    pub(super) fn leave_held(&self) {
        let allowed = self.with_calls(|calls| calls.can_leave_held());
        let held = self.held.borrow().clone();
        if let Some(held) = held.filter(|_| allowed.unwrap_or(false)) {
            held.hang_up();
            self.refresh_held();
        }
    }

    /// A call changes over, so its own hold is not to be touched.
    pub(super) fn switching(&self) -> bool {
        self.switch.borrow().is_some()
    }

    /// The open call's bar and More menu follow both calls.
    pub(super) fn refresh_held(&self) {
        let Some(open) = self.current.borrow().clone() else {
            return;
        };
        let bar = self.with_calls(|calls| {
            calls.held.map(|held| HeldCall {
                name: held.info.shown_title(),
                can_resume: calls.can_resume(),
                can_leave: calls.can_leave_held(),
                merging: calls.merging,
                can_merge: calls.merge().is_some(),
            })
        });
        open.set_held(bar.flatten());
    }

    // Merging.

    /// Takes the person on hold into the open call. The call on hold ends once they are in.
    pub(super) fn merge(self: &Rc<Self>) {
        let Some(plan) = self.with_calls(|calls| calls.merge()).flatten() else {
            return;
        };
        let serial = self.merges.get().wrapping_add(1);
        self.merges.set(serial);
        self.merging.set(Some(serial));
        self.refresh_held();
        let this = Rc::downgrade(self);
        glib::timeout_add_local_once(MERGE_ANSWER_TIMEOUT, move || {
            if let Some(this) = this.upgrade()
                && this.merging.get() == Some(serial)
            {
                this.settle_merge(false);
            }
        });
        let this = self.clone();
        glib::spawn_future_local(async move {
            let group = match &plan.group_with {
                Some(members) => match this.context.backend.call_group(members).await {
                    Ok(group) => group,
                    Err(error) => {
                        log::warn!("no group chat for the merged call: {error}");
                        if this.merging.get() == Some(serial) {
                            this.settle_merge(false);
                        }
                        return;
                    }
                },
                None => None,
            };
            // Either call can have ended while the chat was made.
            if this.merging.get() != Some(serial) {
                return;
            }
            let running = this.running().filter(|_| this.held.borrow().is_some());
            match running {
                Some(running) => running.send(calling::CallCommand::Merge {
                    callee: plan.callee,
                    replaces: plan.replaces,
                    group_thread: group,
                }),
                None => this.settle_merge(false),
            }
        });
    }

    /// Teams answered a merge. A late answer to an earlier one can come from another call.
    pub(super) fn merge_result(&self, window: &Rc<CallWindow>, succeeded: bool) {
        if self.is_current(window) {
            self.settle_merge(succeeded);
        }
    }

    /// Teams answered a merge, or did not in time.
    fn settle_merge(&self, succeeded: bool) {
        if self.merging.take().is_none() {
            return;
        }
        let left = self.left_in_merge.borrow_mut().take();
        let open = self.current.borrow().clone();
        let held = self.held.borrow().clone();
        if succeeded {
            if let Some(open) = &open {
                open.end_consult();
            }
            if let Some(held) = held {
                held.hang_up();
            }
        } else if let Some(open) = open {
            match left {
                // Nobody is left to try it with, or they are in this call already.
                Some((mri, notice)) => {
                    let came_in = open
                        .model()
                        .tiles()
                        .iter()
                        .any(|tile| Some(&tile.mri) == mri.as_ref());
                    if !came_in {
                        open.notice(&notice);
                    }
                }
                None => open.notice(&gettext("Couldn't merge calls. Try again.")),
            }
        }
        self.refresh_held();
    }

    pub fn decline(&self, ring_id: u64) {
        if self.signal(ring_id, RingSignal::Decline).is_some() {
            self.context.backend.calls.decline(ring_id);
        }
    }

    /// Demo only: Priya calls.
    pub fn demo_ring(self: &Rc<Self>) {
        self.on_ring(crate::calls::demo::ring());
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::{Awake, Lookups};

    #[test]
    fn calls_share_one_promise_to_stay_awake() {
        let log = RefCell::new(Vec::new());
        let awake = Awake::default();
        let follow = |in_call| {
            awake.follow(
                in_call,
                || {
                    log.borrow_mut().push("inhibit".to_owned());
                    7
                },
                |cookie| log.borrow_mut().push(format!("release {cookie}")),
            );
        };
        // A call, a second one beside it on hold, the end of one of them, the end of the last.
        for in_call in [false, true, true, true, false, false] {
            follow(in_call);
        }
        assert_eq!(log.take(), ["inhibit", "release 7"]);
        follow(true);
        follow(false);
        assert_eq!(log.take(), ["inhibit", "release 7"]);
    }

    #[test]
    fn a_session_that_refuses_is_asked_again_and_never_released() {
        let asked = RefCell::new(0);
        let awake = Awake::default();
        let refuse = || {
            *asked.borrow_mut() += 1;
            0
        };
        awake.follow(true, refuse, |_| panic!("nothing to release"));
        awake.follow(true, refuse, |_| panic!("nothing to release"));
        awake.follow(false, refuse, |_| panic!("nothing to release"));
        assert_eq!(*asked.borrow(), 2);
    }

    #[test]
    fn a_channel_change_during_a_lookup_queues_one_more() {
        let mut lookups = Lookups::default();
        assert!(lookups.start("19:channel@thread.tacv2"));
        // The "Meeting started" post arrives while the first lookup runs: a burst queues one.
        assert!(!lookups.start("19:channel@thread.tacv2"));
        assert!(!lookups.start("19:channel@thread.tacv2"));
        assert_eq!(lookups.finish().as_deref(), Some("19:channel@thread.tacv2"));
        // The queued lookup runs; nothing came meanwhile, so it is the last.
        assert!(lookups.start("19:channel@thread.tacv2"));
        assert_eq!(lookups.finish(), None);
    }

    #[test]
    fn a_lookup_without_changes_meanwhile_queues_none() {
        let mut lookups = Lookups::default();
        assert!(lookups.start("19:channel@thread.tacv2"));
        assert_eq!(lookups.finish(), None);
        assert!(lookups.start("19:channel@thread.tacv2"));
    }
}
