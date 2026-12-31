//! Voice messages, after Rusty Teams' `voice_note.rs` and `composer/voice.rs`: the player below a
//! message, and the bar that records one and sends it.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::time::Duration;

use adw::prelude::*;
use calling::voice_recording::{VoiceClip, VoiceRecording};
use gst::prelude::*;
use gtk::glib;
use teams_core::{ImageRef, VoiceNote};

use super::Ctx;
use crate::i18n::{gettext, tr};

const TICK: Duration = Duration::from_millis(200);
const PLAYER_WIDTH: i32 = 280;
/// Longer than a double click.
const NEXT_DISCARD: Duration = Duration::from_millis(600);

/// `1:05`
pub fn time_label(seconds: u64) -> String {
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

/// The sound of one message. Dropped, it stops.
struct Playback {
    playbin: gst::Element,
    _watch: gst::bus::BusWatchGuard,
}

impl Drop for Playback {
    fn drop(&mut self) {
        let _ = self.playbin.set_state(gst::State::Null);
    }
}

impl Playback {
    /// `over` hears its end: true when it was played, false when it cannot be.
    fn start(path: &std::path::Path, over: impl Fn(bool) + 'static) -> Result<Playback, String> {
        gst::init().map_err(|error| error.to_string())?;
        let uri = glib::filename_to_uri(path, None).map_err(|error| error.to_string())?;
        let playbin = gst::ElementFactory::make("playbin")
            .property("uri", uri.as_str())
            .build()
            .map_err(|error| error.to_string())?;
        let bus = playbin.bus().ok_or("no message bus")?;
        let watch = bus
            .add_watch_local(move |_, message| {
                match message.view() {
                    gst::MessageView::Eos(_) => over(true),
                    gst::MessageView::Error(error) => {
                        log::warn!("voice message: {}", error.error());
                        over(false);
                    }
                    _ => {}
                }
                glib::ControlFlow::Continue
            })
            .map_err(|error| error.to_string())?;
        let playback = Playback {
            playbin,
            _watch: watch,
        };
        playback
            .playbin
            .set_state(gst::State::Playing)
            .map_err(|error| error.to_string())?;
        Ok(playback)
    }

    fn position(&self) -> Option<Duration> {
        let position = self.playbin.query_position::<gst::ClockTime>()?;
        Some(Duration::from_nanos(position.nseconds()))
    }

    fn length(&self) -> Option<Duration> {
        let length = self.playbin.query_duration::<gst::ClockTime>()?;
        Some(Duration::from_nanos(length.nseconds()))
    }

    fn seek(&self, to: Duration) {
        let to = gst::ClockTime::from_nseconds(to.as_nanos() as u64);
        let _ = self
            .playbin
            .seek_simple(gst::SeekFlags::FLUSH | gst::SeekFlags::KEY_UNIT, to);
    }
}

thread_local! {
    /// The player that sounds: starting another pauses it.
    static SOUNDING: RefCell<Weak<Player>> = const { RefCell::new(Weak::new()) };
}

struct Player {
    context: Ctx,
    note: VoiceNote,
    button: gtk::Button,
    scale: gtk::Scale,
    time: gtk::Label,
    playback: RefCell<Option<Playback>>,
    playing: Cell<bool>,
    loading: Cell<bool>,
}

impl Player {
    fn show(&self, icon: &str, label: &str) {
        self.button.set_icon_name(icon);
        self.button.set_tooltip_text(Some(label));
    }

    fn show_idle(&self) {
        self.show(
            "media-playback-start-symbolic",
            &gettext("Play voice message"),
        );
    }

    fn toggle(self: &Rc<Self>) {
        if self.loading.get() {
            return;
        }
        if self.playing.get() {
            self.pause();
        } else if self.playback.borrow().is_some() {
            self.go_on();
        } else {
            self.load();
        }
    }

    fn pause(&self) {
        self.playing.set(false);
        if let Some(playback) = self.playback.borrow().as_ref() {
            let _ = playback.playbin.set_state(gst::State::Paused);
        }
        self.show_idle();
    }

    fn go_on(self: &Rc<Self>) {
        let before = SOUNDING.replace(Rc::downgrade(self));
        if let Some(before) = before.upgrade().filter(|before| !Rc::ptr_eq(before, self)) {
            before.pause();
        }
        if let Some(playback) = self.playback.borrow().as_ref() {
            let _ = playback.playbin.set_state(gst::State::Playing);
        }
        self.playing.set(true);
        self.show("media-playback-pause-symbolic", &gettext("Pause"));
        let weak = Rc::downgrade(self);
        glib::timeout_add_local(TICK, move || {
            match weak.upgrade().filter(|player| player.playing.get()) {
                Some(player) => {
                    player.follow();
                    glib::ControlFlow::Continue
                }
                None => glib::ControlFlow::Break,
            }
        });
    }

    fn follow(&self) {
        let playback = self.playback.borrow();
        let Some(playback) = playback.as_ref() else {
            return;
        };
        if let Some(length) = playback.length().filter(|length| !length.is_zero()) {
            self.scale.set_range(0.0, length.as_secs_f64());
        }
        if let Some(position) = playback.position() {
            self.scale.set_value(position.as_secs_f64());
            self.time.set_label(&time_label(position.as_secs()));
        }
    }

    fn load(self: &Rc<Self>) {
        self.loading.set(true);
        self.show(
            "content-loading-symbolic",
            &gettext("Loading voice message"),
        );
        let weak = Rc::downgrade(self);
        let (context, url) = (self.context.clone(), self.note.url.clone());
        glib::spawn_future_local(async move {
            let path = recording_file(&context, &url).await;
            let Some(player) = weak.upgrade() else {
                return;
            };
            player.loading.set(false);
            let over = Rc::downgrade(&player);
            let started = path
                .ok_or_else(|| "the recording did not load".to_owned())
                .and_then(|path| {
                    Playback::start(&path, move |played| {
                        // Not from within the watch: it goes with the playback.
                        let over = over.clone();
                        glib::idle_add_local_once(move || {
                            if let Some(player) = over.upgrade() {
                                player.over(played);
                            }
                        });
                    })
                });
            match started {
                Ok(playback) => {
                    *player.playback.borrow_mut() = Some(playback);
                    player.go_on();
                }
                Err(error) => {
                    log::warn!("voice message: {error}");
                    player.over(false);
                }
            }
        });
    }

    fn over(&self, played: bool) {
        self.playing.set(false);
        self.playback.borrow_mut().take();
        self.scale.set_value(0.0);
        if played {
            self.time
                .set_label(&time_label(u64::from(self.note.seconds)));
            self.show_idle();
        } else {
            self.time
                .set_label(&gettext("The voice message can't be played"));
            self.show("view-refresh-symbolic", &gettext("Try Again"));
        }
    }
}

/// The recording comes the way pictures do, which knows work and personal accounts.
async fn recording_file(context: &Ctx, url: &str) -> Option<PathBuf> {
    if context.backend.demo {
        return crate::backend::demo_voice_file(context.backend.demo_folder()?);
    }
    let image = ImageRef {
        id: url.to_owned(),
        url: url.to_owned(),
        width: None,
        height: None,
        alt: None,
    };
    context.backend.image_file(&image).await
}

/// Play or pause, where it is, and the time.
pub fn player(context: &Ctx, note: &VoiceNote) -> gtk::Widget {
    let button = gtk::Button::builder()
        .valign(gtk::Align::Center)
        .css_classes(["flat", "circular"])
        .build();
    let scale = gtk::Scale::with_range(
        gtk::Orientation::Horizontal,
        0.0,
        f64::from(note.seconds.max(1)),
        1.0,
    );
    scale.set_hexpand(true);
    scale.update_property(&[gtk::accessible::Property::Label(&gettext(
        "Position in the voice message",
    ))]);
    let time = gtk::Label::builder()
        .label(time_label(u64::from(note.seconds)))
        .css_classes(["caption", "numeric"])
        .margin_end(12)
        .build();
    let row = gtk::Box::builder()
        .spacing(6)
        .width_request(PLAYER_WIDTH)
        .halign(gtk::Align::Start)
        .css_classes(["card", "voice-note"])
        .build();
    row.append(&button);
    row.append(&scale);
    row.append(&time);
    let player = Rc::new(Player {
        context: context.clone(),
        note: note.clone(),
        button: button.clone(),
        scale: scale.clone(),
        time,
        playback: RefCell::default(),
        playing: Cell::default(),
        loading: Cell::default(),
    });
    player.show_idle();
    let weak = Rc::downgrade(&player);
    scale.connect_change_value(move |_, _, value| {
        if let Some(player) = weak.upgrade()
            && let Some(playback) = player.playback.borrow().as_ref()
        {
            playback.seek(Duration::from_secs_f64(value.max(0.0)));
        }
        glib::Propagation::Proceed
    });
    // The row owns the player: scrolled away or left, it stops.
    let owner = RefCell::new(Some(player.clone()));
    row.connect_destroy(move |_| {
        owner.borrow_mut().take();
    });
    let weak = Rc::downgrade(&player);
    button.connect_clicked(move |_| {
        if let Some(player) = weak.upgrade() {
            player.toggle();
        }
    });
    row.upcast()
}

type Problem = dyn Fn(&str);
type Shown = dyn Fn(bool);
type Send = dyn Fn(&str, Arc<VoiceClip>) -> async_channel::Receiver<Result<(), String>>;

/// What was recorded and not sent, by conversation, the oldest first.
struct Unsent<T>(HashMap<String, Vec<T>>);

impl<T: Clone> Unsent<T> {
    fn add(&mut self, chat: String, clip: T) {
        self.0.entry(chat).or_default().push(clip);
    }

    fn first(&self, chat: &str) -> Option<T> {
        self.0.get(chat)?.first().cloned()
    }

    fn take_first(&mut self, chat: &str) -> Option<T> {
        let clips = self.0.get_mut(chat)?;
        let clip = (!clips.is_empty()).then(|| clips.remove(0));
        if clips.is_empty() {
            self.0.remove(chat);
        }
        clip
    }
}

thread_local! {
    /// Voice messages being written or uploaded, in every window: a restart would lose them.
    static ON_THE_WAY: Cell<u32> = const { Cell::new(0) };
}

/// Counts one voice message as on its way until dropped.
struct OnTheWay;

impl OnTheWay {
    fn new() -> OnTheWay {
        ON_THE_WAY.set(ON_THE_WAY.get() + 1);
        OnTheWay
    }
}

impl Drop for OnTheWay {
    fn drop(&mut self) {
        ON_THE_WAY.set(ON_THE_WAY.get() - 1);
    }
}

/// The reason of a failure, also when nobody is left to name one.
fn reason(detail: String) -> String {
    if detail.is_empty() {
        gettext("it was interrupted")
    } else {
        detail
    }
}

/// The bar in place of the message box while a voice message is recorded.
pub struct Recorder {
    pub widget: gtk::Box,
    time: gtk::Label,
    dot: gtk::Image,
    discard: gtk::Button,
    send: gtk::Button,
    /// The open conversation.
    chat: RefCell<String>,
    /// Running, for the open conversation.
    recording: RefCell<Option<VoiceRecording>>,
    /// Recorded and not sent, by conversation: a failure can be tried again, and a recording ended
    /// by leaving the conversation waits there.
    unsent: RefCell<Unsent<Arc<VoiceClip>>>,
    /// Takes over what is not sent once this recorder's window is gone.
    heir: RefCell<Option<Rc<Recorder>>>,
    /// Counts what the bar shows, so a late answer changes the bar only while it is still about it.
    serial: Cell<u32>,
    on_send: RefCell<Option<Box<Send>>>,
    /// The bar shows, or the message box comes back.
    on_shown: RefCell<Option<Box<Shown>>>,
    on_problem: RefCell<Option<Box<Problem>>>,
}

impl Recorder {
    pub fn new() -> Rc<Recorder> {
        let discard = gtk::Button::builder()
            .icon_name("user-trash-symbolic")
            .tooltip_text(gettext("Discard Recording"))
            .css_classes(["flat", "circular"])
            .build();
        let send = gtk::Button::builder()
            .icon_name(format!("{}-send-symbolic", crate::APP_ID))
            .tooltip_text(gettext("Send Voice Message"))
            .css_classes(["suggested-action", "circular"])
            .build();
        let dot = gtk::Image::builder()
            .icon_name("media-record-symbolic")
            .css_classes(["error"])
            .build();
        let time = gtk::Label::builder()
            .xalign(0.0)
            .hexpand(true)
            .css_classes(["numeric"])
            .build();
        let widget = gtk::Box::builder().spacing(6).visible(false).build();
        widget.append(&discard);
        widget.append(&dot);
        widget.append(&time);
        widget.append(&send);
        let recorder = Rc::new(Recorder {
            widget,
            time,
            dot,
            discard: discard.clone(),
            send: send.clone(),
            chat: RefCell::default(),
            recording: RefCell::default(),
            unsent: RefCell::new(Unsent(HashMap::new())),
            heir: RefCell::default(),
            serial: Cell::default(),
            on_send: RefCell::default(),
            on_shown: RefCell::default(),
            on_problem: RefCell::default(),
        });
        let weak = Rc::downgrade(&recorder);
        discard.connect_clicked(move |_| {
            if let Some(recorder) = weak.upgrade() {
                recorder.discard();
            }
        });
        let weak = Rc::downgrade(&recorder);
        send.connect_clicked(move |_| {
            if let Some(recorder) = weak.upgrade() {
                recorder.send();
            }
        });
        // Never record out of sight: another page, or the window hidden to the background.
        let weak = Rc::downgrade(&recorder);
        recorder.widget.connect_unmap(move |_| {
            if let Some(recorder) = weak.upgrade() {
                recorder.finish(false);
            }
        });
        recorder
    }

    pub fn connect(
        &self,
        send: impl Fn(&str, Arc<VoiceClip>) -> async_channel::Receiver<Result<(), String>> + 'static,
        shown: impl Fn(bool) + 'static,
        problem: impl Fn(&str) + 'static,
    ) {
        *self.on_send.borrow_mut() = Some(Box::new(send));
        *self.on_shown.borrow_mut() = Some(Box::new(shown));
        *self.on_problem.borrow_mut() = Some(Box::new(problem));
    }

    /// Another conversation opens. A running recording ends and waits in its own.
    pub fn show_chat(self: &Rc<Self>, chat: &str) {
        if *self.chat.borrow() == chat {
            return;
        }
        self.finish(false);
        // Its own flag: `is_visible` is also false when only a parent is hidden.
        if self.widget.get_visible() {
            self.hide();
        }
        *self.chat.borrow_mut() = chat.to_owned();
        self.show_unsent();
    }

    /// A recording runs, or one waits to be sent or is on its way.
    pub fn has_unsent(&self) -> bool {
        self.recording.borrow().is_some()
            || !self.unsent.borrow().0.is_empty()
            || ON_THE_WAY.get() > 0
    }

    /// This recorder's window goes away: what is recorded and not sent waits in `heir`, also what
    /// is still being written or fails to be sent later.
    pub fn leave_to(self: &Rc<Self>, heir: &Rc<Recorder>) {
        *self.heir.borrow_mut() = Some(heir.clone());
        self.finish(false);
        let unsent = std::mem::take(&mut self.unsent.borrow_mut().0);
        for (chat, clips) in unsent {
            for clip in clips {
                heir.keep(chat.clone(), clip);
            }
        }
    }

    /// The open conversation's oldest unsent message, to send or to discard. False without one.
    fn show_unsent(&self) -> bool {
        let clip = self.unsent.borrow().first(&self.chat.borrow());
        let Some(seconds) = clip.map(|clip| clip.seconds) else {
            return false;
        };
        self.serial.set(self.serial.get().wrapping_add(1));
        self.dot.set_visible(false);
        self.time.set_label(&time_label(u64::from(seconds)));
        self.busy(false);
        self.show(true);
        true
    }

    /// One is dealt with: the next unsent one shows, or the message box.
    fn show_next(&self) {
        if !self.show_unsent() {
            self.hide();
        }
    }

    fn show(&self, shown: bool) {
        self.widget.set_visible(shown);
        if let Some(on_shown) = self.on_shown.borrow().as_ref() {
            on_shown(shown);
        }
    }

    pub fn start(self: &Rc<Self>, recording: VoiceRecording) {
        self.serial.set(self.serial.get().wrapping_add(1));
        let serial = self.serial.get();
        *self.recording.borrow_mut() = Some(recording);
        self.busy(false);
        self.dot.set_visible(true);
        self.time.set_label(&time_label(0));
        self.show(true);
        self.send.grab_focus();
        let weak = Rc::downgrade(self);
        glib::timeout_add_local(TICK, move || {
            let Some(recorder) = weak
                .upgrade()
                .filter(|recorder| recorder.serial.get() == serial)
            else {
                return glib::ControlFlow::Break;
            };
            let ended = {
                let recording = recorder.recording.borrow();
                let Some(recording) = recording.as_ref() else {
                    return glib::ControlFlow::Break;
                };
                let seconds = recording.elapsed().as_secs();
                recorder.time.set_label(&time_label(seconds));
                recording.ended()
            };
            // The longest time is over, or the microphone failed.
            if ended {
                recorder.finish(false);
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        });
    }

    fn busy(&self, busy: bool) {
        self.send.set_sensitive(!busy);
        self.discard.set_sensitive(!busy);
    }

    /// Forgets what the bar shows: the running recording, or else the unsent message.
    fn discard(self: &Rc<Self>) {
        let recording = self.recording.borrow_mut().take();
        if recording.is_none() {
            self.unsent.borrow_mut().take_first(&self.chat.borrow());
        }
        if !self.show_unsent() {
            self.hide();
            return;
        }
        // The second click of a double click must not delete the next one too.
        self.busy(true);
        let (weak, serial) = (Rc::downgrade(self), self.serial.get());
        glib::timeout_add_local_once(NEXT_DISCARD, move || {
            if let Some(recorder) = weak
                .upgrade()
                .filter(|recorder| recorder.serial.get() == serial)
            {
                recorder.busy(false);
            }
        });
    }

    fn hide(&self) {
        self.serial.set(self.serial.get().wrapping_add(1));
        self.show(false);
    }

    fn problem(&self, text: &str) {
        let heir = self.heir.borrow().clone();
        if let Some(heir) = heir {
            heir.problem(text);
            return;
        }
        if let Some(problem) = self.on_problem.borrow().as_ref() {
            problem(text);
        }
    }

    /// Sends what the bar shows: the running recording, or else the unsent message.
    fn send(self: &Rc<Self>) {
        if self.recording.borrow().is_some() {
            self.finish(true);
            return;
        }
        let chat = self.chat.borrow().clone();
        let clip = self.unsent.borrow_mut().take_first(&chat);
        if let Some(clip) = clip {
            self.deliver(chat, clip, self.serial.get());
        }
    }

    /// Ends the recording and keeps what was said, to `send` it at once or when asked. It stays
    /// with its conversation, whichever is open when the file is ready.
    fn finish(self: &Rc<Self>, send: bool) {
        let Some(recording) = self.recording.borrow_mut().take() else {
            return;
        };
        self.busy(true);
        self.dot.set_visible(false);
        let chat = self.chat.borrow().clone();
        let (this, serial) = (self.clone(), self.serial.get());
        let on_the_way = OnTheWay::new();
        glib::spawn_future_local(async move {
            let _on_the_way = on_the_way;
            // The end of the file takes a moment.
            let clip = gtk::gio::spawn_blocking(move || recording.finish())
                .await
                .unwrap_or_else(|_| Err(String::new()));
            match clip {
                Ok(clip) if send => this.deliver(chat, Arc::new(clip), serial),
                Ok(clip) => this.keep(chat, Arc::new(clip)),
                Err(detail) => {
                    let detail = reason(detail);
                    log::warn!("voice message not recorded: {detail}");
                    this.problem(&tr!("The recording failed: {detail}", detail = detail));
                    if this.serial.get() == serial {
                        this.show_next();
                    }
                }
            }
        });
    }

    /// Not sent: it waits in its conversation.
    fn keep(&self, chat: String, clip: Arc<VoiceClip>) {
        let heir = self.heir.borrow().clone();
        if let Some(heir) = heir {
            heir.keep(chat, clip);
            return;
        }
        let here = *self.chat.borrow() == chat;
        self.unsent.borrow_mut().add(chat, clip);
        if here && self.recording.borrow().is_none() {
            self.show_unsent();
        }
    }

    /// The bar follows it only while it still shows what it showed at `serial`: by now another
    /// recording may run in it.
    fn deliver(self: &Rc<Self>, chat: String, clip: Arc<VoiceClip>, serial: u32) {
        // This window is gone: the next one sends it, whatever its own bar shows.
        let heir = self.heir.borrow().clone();
        if let Some(heir) = heir {
            let stale = heir.serial.get().wrapping_sub(1);
            heir.deliver(chat, clip, stale);
            return;
        }
        let answer = self
            .on_send
            .borrow()
            .as_ref()
            .map(|send| send(&chat, clip.clone()));
        let Some(answer) = answer else {
            return;
        };
        if self.serial.get() == serial {
            self.busy(true);
            self.time.set_label(&gettext("Sending voice message"));
        }
        let this = self.clone();
        let on_the_way = OnTheWay::new();
        glib::spawn_future_local(async move {
            let _on_the_way = on_the_way;
            let sent = answer.recv().await.unwrap_or_else(|_| Err(String::new()));
            match sent {
                Ok(()) if this.serial.get() == serial => this.show_next(),
                Ok(()) => {}
                Err(detail) => {
                    this.problem(&tr!(
                        "The voice message was not sent: {detail}",
                        detail = reason(detail)
                    ));
                    this.keep(chat, clip);
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_minutes_and_seconds() {
        assert_eq!(time_label(0), "0:00");
        assert_eq!(time_label(65), "1:05");
        assert_eq!(time_label(600), "10:00");
    }

    #[test]
    fn a_message_is_on_its_way_until_it_is_dealt_with() {
        let first = OnTheWay::new();
        let second = OnTheWay::new();
        assert_eq!(ON_THE_WAY.get(), 2);
        drop(first);
        assert_eq!(ON_THE_WAY.get(), 1);
        drop(second);
        assert_eq!(ON_THE_WAY.get(), 0);
    }

    #[test]
    fn unsent_messages_wait_in_their_chat_one_after_the_other() {
        let mut unsent = Unsent(HashMap::new());
        unsent.add("a".to_owned(), 1);
        unsent.add("a".to_owned(), 2);
        unsent.add("b".to_owned(), 3);
        assert_eq!(unsent.first("a"), Some(1));
        assert_eq!(unsent.take_first("a"), Some(1));
        assert_eq!(unsent.take_first("a"), Some(2));
        assert_eq!(unsent.take_first("a"), None);
        assert_eq!(unsent.first("b"), Some(3));
        assert_eq!(unsent.take_first("b"), Some(3));
        assert!(unsent.0.is_empty());
    }
}
