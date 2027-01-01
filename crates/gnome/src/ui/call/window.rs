//! A call in its own window, like Teams: the people in the call with their video, a shared
//! screen on the stage, the call's state and length, and the controls. The camera and
//! microphone buttons switch on and off; their arrows pick the device (and, for the microphone,
//! show the level row and the noise settings). Share opens the system's screen picker (or a
//! list on X11). The speaker button picks where the call plays.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::time::{Duration, Instant};

use adw::prelude::*;
use calling::video_frame::{VideoHub, VideoKey, VideoPicture};
use calling::{
    CallCommand, CallHandle, CallUpdate, CaptionState, DeviceChoice, EndReason, HoldState,
    MuteCommand, SPOKEN_LANGUAGES, ShareKind, SharePicker, VideoWant,
};
use gtk::{gdk, gio, glib};
use tokio::sync::mpsc::UnboundedSender;

use super::CallUi;
use super::captions;
use super::health::{self, HealthView};
use super::model::{self, CallModel, Changed, Consult, ConsultTransfer, Tile};
use super::push_to_talk::{self, PushToTalk};
use super::recording::{self, Blocked, RecordAction, RecordMenu};
use super::rooms::Rooms;
use super::share_stage::{ShareStage, ZoomStep};
use super::share_view;
use super::timer::{self, TimerView};
use crate::backend::Command;
use crate::calls::effects;
use crate::calls::sounds::{Player, Tone};
use crate::calls::{CallInfo, CallKind};
use crate::i18n::{gettext, gettext_noop, pgettext, tr};
use crate::ui::conversation::Conversation;
use crate::ui::{Ctx, Target, rows};

/// A reaction floats this long, as in Teams.
const REACTION_SECONDS: u32 = 3;
const LEVEL_CHILD: &str = "level";
/// The camera menu's Effects, in Rusty Teams' order and words (`calls.chrome.*`), in English:
/// the menu translates them.
const EFFECT_ITEMS: [(&str, &str); 4] = [
    (gettext_noop("Mirror My Video"), "effect-mirror"),
    (gettext_noop("Auto Framing"), "effect-framing"),
    (gettext_noop("Adjust Brightness"), "effect-brightness"),
    (gettext_noop("Soft Focus"), "effect-soft-focus"),
];
/// A channel's newest messages searched for its meeting's post.
/// How often the caption band looks again while its lines fade.
const CAPTION_TICK: Duration = Duration::from_millis(100);
/// The caption band is at most this wide, as in Rusty Teams.
const CAPTION_WIDTH: i32 = 720;
/// The transcript follows new entries while scrolled this close to its end.
const TRANSCRIPT_BOTTOM_SLACK: f64 = 4.;
/// The recording notice's Accept is enabled once the notice has been drawn this many frames
/// (libadwaita focuses its response on the second) and shown this long (microseconds).
const CONSENT_FRAMES: u32 = 3;
const CONSENT_DELAY_US: i64 = 500_000;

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
            .tooltip_text(gettext("Microphone level"))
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

/// A video picture as GTK paints it, without copying the pixels.
struct PictureBytes(Arc<VideoPicture>);

impl AsRef<[u8]> for PictureBytes {
    fn as_ref(&self) -> &[u8] {
        &self.0.bgra
    }
}

pub(super) fn texture(picture: Arc<VideoPicture>) -> Option<gdk::Texture> {
    let (width, height) = (picture.width, picture.height);
    if width == 0 || height == 0 {
        return None;
    }
    let stride = width as usize * 4;
    let bytes = glib::Bytes::from_owned(PictureBytes(picture));
    Some(
        gdk::MemoryTexture::new(
            width as i32,
            height as i32,
            gdk::MemoryFormat::B8g8r8a8,
            &bytes,
            stride,
        )
        .upcast(),
    )
}

/// A picture asks for its video's own size; this keeps it at `width` × `height` at most.
pub(super) fn sized(child: &gtk::Widget, width: i32, height: i32) -> adw::Clamp {
    let clamp = |orientation, size, child: &gtk::Widget| {
        adw::Clamp::builder()
            .orientation(orientation)
            .maximum_size(size)
            .tightening_threshold(size)
            .child(child)
            .build()
    };
    clamp(
        gtk::Orientation::Horizontal,
        width,
        clamp(gtk::Orientation::Vertical, height, child).upcast_ref(),
    )
}

/// Sizes of a tile's picture area and avatar for how many people the stage holds. `tight`: the
/// window has no room for a large one.
fn tile_size(count: usize, content: bool, tight: bool) -> (i32, i32, i32) {
    match (content, count) {
        (true, _) => (160, 90, 48),
        (false, 0..=2) if tight => (288, 162, 96),
        (false, 0 | 1) => (480, 270, 128),
        (false, 2) => (320, 180, 96),
        // Two rows of two still fit the stage of the default window.
        (false, 3..=4) => (272, 153, 88),
        (false, _) => (240, 135, 72),
    }
}

const LEAST_WINDOW_WIDTH: i32 = 360;

/// Holds in a window up to this many pixels wide.
fn up_to(width: i32) -> adw::BreakpointCondition {
    adw::BreakpointCondition::new_length(
        adw::BreakpointConditionLengthType::MaxWidth,
        f64::from(width),
        adw::LengthUnit::Px,
    )
}

/// What the More menu shows: it is built again only when this changes.
#[derive(Debug, Clone, PartialEq, Eq)]
struct MoreMenu {
    kind: CallKind,
    held: bool,
    captions_on: bool,
    record: RecordMenu,
    /// Incoming video is off: Turn on incoming video, as Rusty Teams' `incoming_video_item`.
    incoming_off: bool,
    /// Whiteboard, in a meeting you are in.
    whiteboard: bool,
    /// Timer, for who may start one and while none runs.
    timer: bool,
    /// Return to Main Meeting, in a breakout room.
    room: bool,
    /// Breakout Rooms, for the organizer.
    breakout_rooms: bool,
    /// Join, for the room Teams wanted to move you to during a hold.
    missed_room: Option<String>,
    /// Merge Calls shows; true while Teams merges them.
    merge: Option<bool>,
}

/// A reason row under an entry of the More menu's first page, beside entries with a check box
/// (Show Transcript), starts this much further in to line up with the entry's text.
const CHECK_INDENT: i32 = 21;

/// Record and Transcribe: a submenu with the starts or stops, or the entry alone, greyed out,
/// when neither may start. Under each blocked entry a custom row says why; `reasons` collects
/// their ids for the popover, and whether they sit on the first page.
fn append_record(
    menu: &gio::Menu,
    record: &RecordMenu,
    reasons: &mut Vec<(String, Blocked, bool)>,
) {
    let mut reason = |menu: &gio::Menu, blocked: Blocked, first_page: bool| {
        let id = format!("record-reason-{}", reasons.len());
        let item = gio::MenuItem::new(None, None);
        item.set_attribute_value("custom", Some(&id.to_variant()));
        menu.append_item(&item);
        reasons.push((id, blocked, first_page));
    };
    match record {
        RecordMenu::Hidden => {}
        RecordMenu::Blocked(blocked) => {
            menu.append(Some(&recording::menu_label()), Some("call.record-blocked"));
            reason(menu, *blocked, true);
        }
        RecordMenu::Entries(entries) => {
            let submenu = gio::Menu::new();
            for entry in entries {
                match entry.blocked {
                    Some(blocked) => {
                        submenu.append(Some(&gettext(entry.label)), Some("call.record-blocked"));
                        reason(&submenu, blocked, false);
                    }
                    None => {
                        let item = gio::MenuItem::new(Some(&gettext(entry.label)), None);
                        item.set_action_and_target_value(
                            Some("call.record"),
                            Some(&entry.action.key().to_variant()),
                        );
                        submenu.append_item(&item);
                    }
                }
            }
            menu.append_submenu(Some(&recording::menu_label()), &submenu);
        }
    }
}

/// Why an entry is greyed out, small and dim under it; a lock unless a start is on its way.
fn reason_row(blocked: Blocked, indent: i32) -> gtk::Widget {
    let row = gtk::Box::builder()
        .spacing(6)
        .margin_start(12 + indent)
        .margin_end(12)
        .margin_bottom(6)
        .css_classes(["dimmed"])
        .build();
    if blocked.locked {
        row.append(
            &gtk::Image::builder()
                .icon_name("system-lock-screen-symbolic")
                .pixel_size(12)
                .valign(gtk::Align::Start)
                .build(),
        );
    }
    row.append(
        &gtk::Label::builder()
            .label(gettext(blocked.reason))
            .wrap(true)
            .max_width_chars(30)
            .xalign(0.)
            .css_classes(["caption"])
            .build(),
    );
    row.upcast()
}

struct TileWidgets {
    media: gtk::Overlay,
    stack: gtk::Stack,
    picture: gtk::Picture,
    ring: gtk::Box,
    muted: gtk::Image,
    sharing: gtk::Image,
    caption: gtk::Label,
    /// Mute and Remove From Meeting, for those who may; (can mute, can remove) as built.
    menu: gtk::MenuButton,
    menu_built: Cell<(bool, bool)>,
    /// Video pictures arrived since the camera came on.
    showing_video: Cell<bool>,
}

/// The call on hold beside the open one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldCall {
    pub name: String,
    pub can_resume: bool,
    pub can_leave: bool,
    pub merging: bool,
    pub can_merge: bool,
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
    /// A group chat's room while nobody else is in it.
    empty_room: adw::StatusPage,
    scroller: gtk::ScrolledWindow,
    whiteboard_page: gtk::Box,
    whiteboard_label: gtk::Label,
    whiteboard_open: gtk::Button,
    tiles: RefCell<Vec<(Tile, TileWidgets)>>,
    tile_size: Cell<(i32, i32, i32)>,
    /// The call beside the panel does not fit: the panel covers it.
    narrow: adw::Breakpoint,
    /// Nor do large tiles fit the window: they are smaller.
    tight: adw::Breakpoint,
    is_tight: Cell<bool>,
    video: Arc<VideoHub>,
    sent_wants: RefCell<Vec<VideoWant>>,
    self_view: gtk::Picture,
    /// Someone else's shared screen: on the stage or popped out, zoomed or not.
    share_stage: Rc<ShareStage>,
    pop_out: gtk::Button,
    share_banner: adw::Banner,
    /// Call health: the header's signal bars with their popover, and the unstable network banner.
    health: HealthView,
    camera: adw::SplitButton,
    camera_popover: gtk::PopoverMenu,
    mic: adw::SplitButton,
    mic_popover: gtk::PopoverMenu,
    share: gtk::MenuButton,
    share_popover: gtk::PopoverMenu,
    stop_share: gtk::Button,
    speaker_popover: gtk::PopoverMenu,
    more: gtk::MenuButton,
    more_popover: gtk::PopoverMenu,
    /// What the More menu was built from: it is built again only when that changes.
    more_built: RefCell<Option<MoreMenu>>,
    stage_stack: gtk::Stack,
    held_page: adw::StatusPage,
    resume: gtk::Button,
    consult_bar: gtk::Box,
    /// Who waits in the lobby, with Admit and Deny, for those who may admit.
    lobby_bar: gtk::Box,
    lobby_title: gtk::Label,
    lobby_admit_all: gtk::Button,
    mute_everyone: gtk::Button,
    lobby_list: gtk::ListBox,
    /// Who was waiting at the last look, with their toast: a newcomer gets one, and it goes
    /// when they are let in or turned away.
    lobby_seen: RefCell<Vec<(String, adw::Toast)>>,
    /// The guests the lobby list shows: rebuilt only when they change, not on every speaker.
    lobby_rows: RefCell<Vec<(String, String)>>,
    consult_label: gtk::Label,
    consult_resume: gtk::Button,
    consult_transfer: gtk::Button,
    held_resume: gtk::Button,
    held_leave: gtk::Button,
    /// Above the Chat panel: whose chat it is.
    chat_title: adw::WindowTitle,
    consult: RefCell<Option<Consult>>,
    /// The call on hold beside this one.
    held: RefCell<Option<HeldCall>>,
    /// The meeting's breakout rooms, for its organizer.
    rooms: Rc<Rooms>,
    /// The room Teams wanted to move you to while this call could not go there.
    missed_move: RefCell<Option<calling::BreakoutMove>>,
    /// The notice that offers it.
    missed_toast: RefCell<Option<adw::Toast>>,
    meter: LevelMeter,
    actions: gio::SimpleActionGroup,
    end_page: adw::StatusPage,
    retry: gtk::Button,
    toasts: adw::ToastOverlay,
    hand_button: gtk::Button,
    /// Reactions float up here for a moment.
    floating: gtk::Box,
    /// Ctrl+Space held while muted, and Rusty Teams' chip saying so on the stage.
    push_to_talk: Cell<PushToTalk>,
    push_to_talk_hint: gtk::Label,
    /// The chat beside the call, as Teams' Chat panel; made when first shown.
    chat_split: adw::OverlaySplitView,
    chat_view: adw::ToolbarView,
    chat_button: gtk::ToggleButton,
    chat: RefCell<Option<Rc<Conversation>>>,
    /// The side panel holds the chat or the transcript, one at a time.
    panel_stack: gtk::Stack,
    /// Live captions over the bottom of the stage: the newest lines, or that they start.
    captions_band: adw::Clamp,
    caption_rows: Vec<(gtk::Box, gtk::Label, gtk::Label)>,
    caption_hint: gtk::Label,
    caption_ticker: RefCell<Option<glib::SourceId>>,
    /// The meeting's live transcript: rows made from the first time it is shown.
    transcript_list: gtk::ListBox,
    transcript_rows: RefCell<Vec<(gtk::ListBoxRow, gtk::Label, gtk::Label)>>,
    transcript_built: Cell<bool>,
    transcript_search: gtk::SearchEntry,
    transcript_placeholder: gtk::Label,
    transcript_latest: gtk::Button,
    /// Scrolled to the end: new entries keep it there.
    transcript_follow: Cell<bool>,
    /// "Recording" or "Transcribing" in the header, for everyone in the meeting.
    recording: gtk::Box,
    timer: TimerView,
    recording_label: gtk::Label,
    consent: RefCell<Option<adw::AlertDialog>>,
    ticker: RefCell<Option<glib::SourceId>>,
    ringback: RefCell<Option<Player>>,
    /// The sound of the meeting's timer at zero.
    chime: RefCell<Option<Player>>,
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
            .title(info.shown_title())
            .icon_name(crate::APP_ID)
            .default_width(760)
            .default_height(580)
            .width_request(LEAST_WINDOW_WIDTH)
            .height_request(400)
            .build();
        window.add_css_class("call-window");

        let title = adw::WindowTitle::new(&info.shown_title(), "");
        let header = adw::HeaderBar::builder().title_widget(&title).build();
        // Teams tells everyone in the meeting that it is recorded or transcribed.
        let recording_label = gtk::Label::new(None);
        let recording = gtk::Box::builder()
            .spacing(6)
            .valign(gtk::Align::Center)
            .visible(false)
            .css_classes(["call-recording", "heading"])
            .build();
        recording.append(
            &gtk::Box::builder()
                .valign(gtk::Align::Center)
                .css_classes(["call-recording-dot"])
                .build(),
        );
        recording.append(&recording_label);
        let health = HealthView::new();
        header.pack_start(&health.button);
        header.pack_start(&recording);
        let timer = TimerView::new();
        header.pack_end(&timer.root);
        let people = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            // The tiles only show who is there: neither they nor the grid take the focus, only
            // a tile's Options button does.
            .focusable(false)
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
        // A shared screen takes the stage; the people move to a strip below it.
        let share_stage = ShareStage::new();
        let stage = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .build();
        stage.append(&share_stage.slot);
        // A shared whiteboard opens in the browser: the stage says who shares it, as Rusty
        // Teams' `whiteboard_stage`.
        let whiteboard_open = gtk::Button::builder()
            .label(gettext("Open in Browser"))
            .action_name("call.whiteboard")
            .halign(gtk::Align::Center)
            .css_classes(["pill"])
            .build();
        let whiteboard_label = gtk::Label::builder()
            .wrap(true)
            .justify(gtk::Justification::Center)
            .css_classes(["title-3"])
            .build();
        let whiteboard_page = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(12)
            .vexpand(true)
            .valign(gtk::Align::Center)
            .margin_top(12)
            .margin_bottom(12)
            .visible(false)
            .build();
        whiteboard_page.append(
            &gtk::Image::builder()
                .icon_name("document-edit-symbolic")
                .pixel_size(48)
                .css_classes(["dimmed"])
                .build(),
        );
        whiteboard_page.append(&whiteboard_label);
        whiteboard_page.append(&whiteboard_open);
        stage.append(&whiteboard_page);
        // "Mute Everyone" above the people, for organizers.
        let mute_everyone = gtk::Button::builder()
            .label(gettext("Mute Everyone"))
            .action_name("call.mute-all")
            .halign(gtk::Align::End)
            .margin_top(12)
            .margin_end(12)
            .visible(false)
            .css_classes(["pill"])
            .build();
        stage.append(&mute_everyone);
        stage.append(&scroller);
        // Your own video, small in the corner, as in Teams.
        let self_view = gtk::Picture::builder()
            .content_fit(gtk::ContentFit::Cover)
            .width_request(192)
            .height_request(108)
            .visible(false)
            .overflow(gtk::Overflow::Hidden)
            .tooltip_text(gettext("Your video"))
            .css_classes(["self-view"])
            .build();
        let stage_overlay = gtk::Overlay::builder().child(&stage).build();
        // Meet Now in a group chat rings nobody: the empty room says how the others get here.
        let empty_room = adw::StatusPage::builder()
            .icon_name("system-users-symbolic")
            .title(gettext("Waiting for Others to Join"))
            .description(gettext(
                "Nobody is rung. The others see the call in the chat and can join it.",
            ))
            .can_target(false)
            .visible(false)
            .build();
        stage_overlay.add_overlay(&empty_room);
        let self_view_box = sized(self_view.upcast_ref(), 192, 108);
        self_view_box.set_halign(gtk::Align::End);
        self_view_box.set_valign(gtk::Align::End);
        self_view_box.set_margin_end(12);
        self_view_box.set_margin_bottom(12);
        stage_overlay.add_overlay(&self_view_box);
        let floating = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .halign(gtk::Align::Start)
            .margin_start(18)
            .build();
        // Live captions: a dark band over the bottom of the stage, readable over video.
        let caption_hint = gtk::Label::builder()
            .label(captions::starting())
            .xalign(0.0)
            .css_classes(["caption-hint"])
            .build();
        let caption_column = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(4)
            .css_classes(["call-captions"])
            .build();
        caption_column.append(&caption_hint);
        let caption_rows: Vec<_> = (0..2)
            .map(|_| {
                let speaker = gtk::Label::builder()
                    .valign(gtk::Align::Start)
                    .css_classes(["heading"])
                    .build();
                let text = gtk::Label::builder()
                    .wrap(true)
                    .wrap_mode(gtk::pango::WrapMode::WordChar)
                    .xalign(0.0)
                    .hexpand(true)
                    .build();
                let row = gtk::Box::builder().spacing(6).build();
                row.append(&speaker);
                row.append(&text);
                caption_column.append(&row);
                (row, speaker, text)
            })
            .collect();
        let captions_band = adw::Clamp::builder()
            .maximum_size(CAPTION_WIDTH)
            .tightening_threshold(CAPTION_WIDTH)
            .child(&caption_column)
            .margin_start(24)
            .margin_end(24)
            .visible(false)
            .build();
        // Reactions float above the captions, so neither hides the other.
        let stage_bottom = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .valign(gtk::Align::End)
            .margin_bottom(18)
            .can_target(false)
            .build();
        stage_bottom.append(&floating);
        stage_bottom.append(&captions_band);
        stage_overlay.add_overlay(&stage_bottom);
        let push_to_talk_hint = gtk::Label::builder()
            .label(push_to_talk::hint())
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Start)
            .margin_top(12)
            .visible(false)
            .can_target(false)
            .css_classes(["call-push-to-talk"])
            .build();
        stage_overlay.add_overlay(&push_to_talk_hint);
        // "You are sharing: <window title>", as written.
        let share_banner = adw::Banner::builder()
            .button_label(gettext("Stop Sharing"))
            .use_markup(false)
            .build();
        // On hold the stage says so, with Resume when you held the call.
        let resume = gtk::Button::builder()
            .label(gettext("Resume"))
            .action_name("call.hold")
            .halign(gtk::Align::Center)
            .css_classes(["pill", "suggested-action"])
            .build();
        let held_page = adw::StatusPage::builder()
            .icon_name("media-playback-pause-symbolic")
            .title(model::on_hold())
            .child(&resume)
            .build();
        let stage_stack = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::Crossfade)
            .build();
        stage_stack.add_named(&stage_overlay, Some("call"));
        stage_stack.add_named(&held_page, Some("held"));
        let lobby_page = adw::StatusPage::builder().title(model::lobby()).build();
        lobby_page.set_paintable(Some(&adw::SpinnerPaintable::new(Some(&lobby_page))));
        stage_stack.add_named(&lobby_page, Some("lobby"));
        // A consult call: the first call waits on hold until it is transferred or resumed.
        let consult_label = gtk::Label::builder()
            .hexpand(true)
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .css_classes(["heading"])
            .build();
        let consult_resume = gtk::Button::builder()
            .action_name("call.consult-resume")
            .build();
        let consult_transfer = gtk::Button::builder()
            .label(gettext("Transfer"))
            .action_name("call.consult-transfer")
            .css_classes(["suggested-action"])
            .build();
        let consult_bar = gtk::Box::builder()
            .spacing(12)
            .visible(false)
            .css_classes(["consult-bar"])
            .build();
        consult_bar.append(&consult_label);
        consult_bar.append(&consult_resume);
        consult_bar.append(&consult_transfer);
        // Any other call on hold: back to it, or out of it.
        let held_resume = gtk::Button::builder()
            .label(gettext("Resume"))
            .action_name("call.resume-held")
            .build();
        let held_leave = gtk::Button::builder()
            .label(gettext("Leave"))
            .action_name("call.leave-held")
            .build();
        consult_bar.append(&held_resume);
        consult_bar.append(&held_leave);

        let lobby_title = gtk::Label::builder()
            .xalign(0.0)
            .wrap(true)
            .hexpand(true)
            .css_classes(["heading"])
            .build();
        let lobby_admit_all = gtk::Button::builder()
            .label(gettext("Admit All"))
            .action_name("call.admit-all")
            .css_classes(["pill", "suggested-action"])
            .build();
        let lobby_head = gtk::Box::builder().spacing(12).build();
        lobby_head.append(&lobby_title);
        lobby_head.append(&lobby_admit_all);
        let lobby_list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["boxed-list"])
            .build();
        let lobby_bar = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .visible(false)
            .css_classes(["lobby-bar"])
            .build();
        lobby_bar.append(&lobby_head);
        lobby_bar.append(&lobby_list);

        let meter = LevelMeter::new();
        let camera_popover = gtk::PopoverMenu::from_model(None::<&gio::MenuModel>);
        let camera = adw::SplitButton::builder()
            .icon_name("camera-disabled-symbolic")
            .action_name("call.camera-toggle")
            .popover(&camera_popover)
            .dropdown_tooltip(gettext("Camera"))
            .direction(gtk::ArrowType::Up)
            .build();
        let mic_popover = gtk::PopoverMenu::from_model(None::<&gio::MenuModel>);
        let share_popover = gtk::PopoverMenu::from_model(None::<&gio::MenuModel>);
        let share = gtk::MenuButton::builder()
            .icon_name("screen-shared-symbolic")
            .tooltip_text(gettext("Share (Ctrl+Shift+E)"))
            .direction(gtk::ArrowType::Up)
            .popover(&share_popover)
            .build();
        let stop_share = gtk::Button::builder()
            .icon_name("screen-shared-symbolic")
            .tooltip_text(gettext("Stop Sharing (Ctrl+Shift+E)"))
            .action_name("call.stop-share")
            .visible(false)
            .css_classes(["suggested-action"])
            .build();
        let speaker_popover = gtk::PopoverMenu::from_model(None::<&gio::MenuModel>);
        let more_popover = gtk::PopoverMenu::from_model(None::<&gio::MenuModel>);
        let more = gtk::MenuButton::builder()
            .icon_name("view-more-symbolic")
            .tooltip_text(gettext("More"))
            .direction(gtk::ArrowType::Up)
            .popover(&more_popover)
            .visible(matches!(info.kind, CallKind::Direct | CallKind::Meeting))
            .build();
        let mic = adw::SplitButton::builder()
            .icon_name("microphone-sensitivity-high-symbolic")
            .action_name("call.mute")
            .popover(&mic_popover)
            .dropdown_tooltip(gettext("Microphone"))
            // The controls sit at the bottom: their menus open upwards.
            .direction(gtk::ArrowType::Up)
            .build();
        let speaker = gtk::MenuButton::builder()
            .icon_name("audio-speakers-symbolic")
            .tooltip_text(gettext("Speaker"))
            .always_show_arrow(true)
            .direction(gtk::ArrowType::Up)
            .popover(&speaker_popover)
            .build();
        let leave = gtk::Button::builder()
            .child(
                &adw::ButtonContent::builder()
                    .icon_name("call-stop-symbolic")
                    .label(gettext("Leave"))
                    .build(),
            )
            .action_name("call.hang-up")
            .tooltip_text(gettext("Leave (Ctrl+Shift+H)"))
            .css_classes(["destructive-action", "pill"])
            .build();
        // Wraps onto a second line in a narrow window instead of widening it.
        let controls = adw::WrapBox::builder()
            .child_spacing(12)
            .line_spacing(12)
            .align(0.5)
            .halign(gtk::Align::Center)
            .margin_top(12)
            .margin_bottom(18)
            .margin_start(12)
            .margin_end(12)
            .css_classes(["call-controls"])
            .build();
        controls.append(&camera);
        controls.append(&mic);
        controls.append(&share);
        controls.append(&stop_share);
        controls.append(&speaker);
        // Raise hand and React: meetings and group calls, as in Teams.
        let meeting = matches!(info.kind, CallKind::Meeting | CallKind::Group);
        let hand_button = gtk::Button::builder()
            .label("\u{270B}")
            .tooltip_text(gettext("Raise Your Hand (Ctrl+Shift+K)"))
            .action_name("call.raise-hand")
            .visible(meeting)
            .css_classes(["call-hand"])
            .build();
        // Screen readers say what the button does, not the emoji on it (the button's label
        // would name it otherwise).
        hand_button.reset_relation(gtk::AccessibleRelation::LabelledBy);
        hand_button.update_property(&[gtk::accessible::Property::Label(&gettext(
            "Raise Your Hand",
        ))]);
        let reactions = gtk::Box::builder().spacing(4).build();
        for reaction in calling::Reaction::ALL {
            let name = rows::reaction_name(reaction.name());
            let button = gtk::Button::builder()
                .label(model::reaction_emoji(&reaction))
                .tooltip_text(&name)
                .action_name("call.react")
                .action_target(&reaction.name().to_variant())
                .css_classes(["flat", "call-reaction"])
                .build();
            button.reset_relation(gtk::AccessibleRelation::LabelledBy);
            button.update_property(&[gtk::accessible::Property::Label(&name)]);
            reactions.append(&button);
        }
        let react = gtk::MenuButton::builder()
            .icon_name("face-smile-symbolic")
            .tooltip_text(gettext("React"))
            .direction(gtk::ArrowType::Up)
            .popover(&gtk::Popover::builder().child(&reactions).build())
            .visible(meeting)
            .build();
        let chat_button = gtk::ToggleButton::builder()
            .icon_name(crate::ui::chat_icon())
            .tooltip_text(gettext("Chat"))
            .build();
        controls.append(&chat_button);
        controls.append(&hand_button);
        controls.append(&react);
        // Rusty Teams' Pop out, beside More while someone else shares.
        let pop_out = gtk::Button::builder()
            .icon_name("window-new-symbolic")
            .tooltip_text(share_view::pop_out_tooltip())
            .visible(false)
            .build();
        pop_out.update_property(&[gtk::accessible::Property::Label(
            &share_view::pop_out_tooltip(),
        )]);
        controls.append(&pop_out);
        controls.append(&more);
        controls.append(&leave);

        let call_view = adw::ToolbarView::new();
        call_view.add_top_bar(&header);
        call_view.add_top_bar(&share_banner);
        call_view.add_top_bar(&health.banner);
        call_view.add_top_bar(&consult_bar);
        call_view.add_top_bar(&lobby_bar);
        call_view.set_content(Some(&stage_stack));
        call_view.add_bottom_bar(&controls);

        let retry = gtk::Button::builder()
            .label(model::retry_label(info.kind))
            .halign(gtk::Align::Center)
            .css_classes(["pill", "suggested-action"])
            .build();
        let dismiss = gtk::Button::builder()
            .label(gettext("Dismiss"))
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
        let chat_title = adw::WindowTitle::new(&gettext("Chat"), &info.shown_title());
        let chat_header = adw::HeaderBar::builder()
            .title_widget(&chat_title)
            .show_start_title_buttons(false)
            .build();
        let chat_view = adw::ToolbarView::new();
        chat_view.add_top_bar(&chat_header);
        // The live transcript, as Rusty Teams' Transcript panel: who said what and when.
        let transcript_header = adw::HeaderBar::builder()
            .title_widget(&adw::WindowTitle::new(
                &gettext("Transcript"),
                &info.shown_title(),
            ))
            .show_start_title_buttons(false)
            .build();
        let transcript_search = gtk::SearchEntry::builder()
            .placeholder_text(gettext("Search transcript"))
            .hexpand(true)
            .margin_start(12)
            .margin_end(12)
            .margin_bottom(6)
            .build();
        let transcript_placeholder = gtk::Label::builder()
            .label(captions::transcript_empty())
            .wrap(true)
            .justify(gtk::Justification::Center)
            .margin_top(24)
            .margin_start(24)
            .margin_end(24)
            .css_classes(["dimmed"])
            .build();
        let transcript_list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["transcript"])
            .build();
        transcript_list.set_placeholder(Some(&transcript_placeholder));
        let transcript_scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&transcript_list)
            .build();
        let transcript_latest = gtk::Button::builder()
            .child(
                &adw::ButtonContent::builder()
                    .icon_name("go-bottom-symbolic")
                    .label(gettext("Jump to Latest"))
                    .build(),
            )
            .halign(gtk::Align::Center)
            .valign(gtk::Align::End)
            .margin_bottom(12)
            .visible(false)
            .css_classes(["pill", "suggested-action"])
            .build();
        let transcript_overlay = gtk::Overlay::builder().child(&transcript_scroller).build();
        transcript_overlay.add_overlay(&transcript_latest);
        let transcript_view = adw::ToolbarView::new();
        transcript_view.add_top_bar(&transcript_header);
        transcript_view.add_top_bar(&transcript_search);
        transcript_view.set_content(Some(&transcript_overlay));
        let panel_stack = gtk::Stack::new();
        panel_stack.add_named(&chat_view, Some("chat"));
        panel_stack.add_named(&transcript_view, Some("transcript"));
        let chat_split = adw::OverlaySplitView::builder()
            .content(&call_view)
            .sidebar(&panel_stack)
            .sidebar_position(gtk::PackType::End)
            .show_sidebar(false)
            .min_sidebar_width(320.0)
            .max_sidebar_width(420.0)
            // Only the user opens and closes the panel: unpinned, libadwaita would show it by
            // itself when the window gets wide (and hide it when narrow).
            .pin_sidebar(true)
            .build();
        // The window's buttons sit in the rightmost header: the chat's while it is open.
        chat_split
            .bind_property("show-sidebar", &header, "show-end-title-buttons")
            .invert_boolean()
            .sync_create()
            .build();
        // Narrow, the panel covers the call and its Chat button: Back returns to the call, as
        // the back button of a page does (Escape and a swipe close it too).
        for panel_header in [&chat_header, &transcript_header] {
            let back = gtk::Button::builder()
                .icon_name("go-previous-symbolic")
                .tooltip_text(gettext("Back"))
                .build();
            chat_split
                .bind_property("collapsed", &back, "visible")
                .sync_create()
                .build();
            let split = chat_split.downgrade();
            back.connect_clicked(move |_| {
                if let Some(split) = split.upgrade() {
                    split.set_show_sidebar(false);
                }
            });
            panel_header.pack_start(&back);
        }
        stack.add_named(&chat_split, Some("call"));
        // In a narrow window the chat covers the call instead of squeezing it. `fit_width` sets
        // how narrow; the last breakpoint that holds counts.
        let [narrow, tight] = [(); 2].map(|()| {
            let breakpoint = adw::Breakpoint::new(up_to(0));
            breakpoint.add_setter(&chat_split, "collapsed", Some(&true.to_value()));
            breakpoint
        });
        stack.add_named(&end_view, Some("ended"));
        let toasts = adw::ToastOverlay::new();
        toasts.set_child(Some(&stack));
        window.set_content(Some(&toasts));
        window.add_breakpoint(narrow.clone());
        window.add_breakpoint(tight.clone());

        let CallHandle {
            commands,
            updates,
            video,
        } = handle;
        let this = Rc::new_cyclic(|weak| CallWindow {
            window,
            context,
            calls,
            model: RefCell::new(model),
            commands,
            title,
            stack,
            people,
            scroller,
            empty_room,
            whiteboard_page,
            whiteboard_label,
            whiteboard_open,
            tiles: RefCell::default(),
            tile_size: Cell::default(),
            narrow,
            tight,
            is_tight: Cell::new(false),
            video,
            sent_wants: RefCell::default(),
            self_view,
            share_stage,
            pop_out,
            share_banner,
            health,
            camera,
            camera_popover,
            mic,
            mic_popover,
            share,
            share_popover,
            stop_share,
            speaker_popover,
            more,
            more_popover,
            more_built: RefCell::default(),
            stage_stack,
            held_page,
            resume,
            consult_bar,
            lobby_bar,
            lobby_title,
            lobby_admit_all,
            mute_everyone,
            lobby_list,
            lobby_seen: RefCell::default(),
            lobby_rows: RefCell::default(),
            consult_label,
            consult_resume,
            consult_transfer,
            held_resume,
            held_leave,
            chat_title,
            consult: RefCell::default(),
            held: RefCell::default(),
            rooms: Rooms::new(weak.clone()),
            missed_move: RefCell::default(),
            missed_toast: RefCell::default(),
            meter,
            actions: gio::SimpleActionGroup::new(),
            end_page,
            retry,
            toasts,
            hand_button,
            floating,
            push_to_talk: Cell::default(),
            push_to_talk_hint,
            chat_split,
            chat_view,
            chat_button,
            chat: RefCell::default(),
            panel_stack,
            captions_band,
            caption_rows,
            caption_hint,
            caption_ticker: RefCell::default(),
            transcript_list,
            transcript_rows: RefCell::default(),
            transcript_built: Cell::new(false),
            transcript_search,
            transcript_placeholder,
            transcript_latest,
            transcript_follow: Cell::new(true),
            recording,
            timer,
            recording_label,
            consent: RefCell::default(),
            ticker: RefCell::default(),
            ringback: RefCell::default(),
            chime: RefCell::default(),
        });
        this.add_actions();
        this.window.insert_action_group("call", Some(&this.actions));
        this.follow_width();
        push_to_talk::connect(&this.window, this.calls.clone());
        let weak = Rc::downgrade(&this);
        this.chat_button.connect_active_notify(move |button| {
            let Some(this) = weak.upgrade() else {
                return;
            };
            if button.is_active() {
                this.panel_stack.set_visible_child_name("chat");
                this.chat_split.set_show_sidebar(true);
                this.set_transcript_state(false);
                this.show_chat();
                // Opened by you: read, also when it was marked as unread.
                if let Some(id) = this.panel_chat() {
                    this.context.stop_keeping_unread(&id);
                }
                this.mark_chat_read();
            } else if this.panel_stack.visible_child_name().as_deref() == Some("chat") {
                this.chat_split.set_show_sidebar(false);
            }
        });
        // The panel closed (in a narrow window, also by a click beside it): nothing is open.
        let weak = Rc::downgrade(&this);
        this.chat_split.connect_show_sidebar_notify(move |split| {
            if !split.shows_sidebar()
                && let Some(this) = weak.upgrade()
            {
                this.chat_button.set_active(false);
                this.set_transcript_state(false);
            }
        });
        this.connect_transcript(&transcript_scroller);
        this.refresh_chat();
        let weak = Rc::downgrade(&this);
        this.share_stage.connect_popped(move || {
            if let Some(this) = weak.upgrade() {
                this.refresh_pop_out();
            }
        });
        let weak = Rc::downgrade(&this);
        this.pop_out.connect_clicked(move |_| {
            if let Some(this) = weak.upgrade()
                && let Some(app) = this.window.application().and_downcast::<adw::Application>()
            {
                this.share_stage.pop_out(&app, this.window.upcast_ref());
            }
        });
        {
            let weak = Rc::downgrade(&this);
            this.share_banner.connect_button_clicked(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.send(CallCommand::StopShare);
                }
            });
            // The list of screens and windows is fresh each time the menu opens (X11 only;
            // the portal dialog lists them itself).
            let weak = Rc::downgrade(&this);
            this.share.connect_active_notify(move |button| {
                if let Some(this) = weak.upgrade()
                    && button.is_active()
                    && this.model.borrow().share_picker == SharePicker::List
                {
                    this.send(CallCommand::ListShareSources);
                }
            });
            let weak = Rc::downgrade(&this);
            dismiss.connect_clicked(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.window.close();
                }
            });
            let weak = Rc::downgrade(&this);
            this.retry.connect_clicked(move |_| {
                if let Some(this) = weak.upgrade() {
                    glib::spawn_future_local(async move { this.call_again().await });
                }
            });
            let weak = Rc::downgrade(&this);
            this.window.connect_close_request(move |_| {
                let Some(this) = weak.upgrade() else {
                    return glib::Propagation::Proceed;
                };
                this.share_stage.bring_back();
                // Closing the call window leaves the call, as in Teams.
                if !this.ended() {
                    this.hang_up();
                }
                glib::Propagation::Proceed
            });
        }
        this.refresh_status();
        this.refresh_people();
        this.refresh_mute();
        this.refresh_camera();
        this.refresh_share();
        this.refresh_devices();
        this.refresh_hold();
        this.listen(updates);
        this
    }

    pub fn send(&self, command: CallCommand) {
        let _ = self.commands.send(command);
    }

    /// The end page's Call Back or Rejoin. The page stays until it is known where it leads, so
    /// it can be tried again; closed meanwhile, nothing more happens.
    async fn call_again(&self) {
        let Some(calls) = self.calls.upgrade() else {
            return;
        };
        let info = CallInfo {
            incoming: false,
            ..self.model.borrow().info.clone()
        };
        if info.kind == CallKind::Group {
            self.retry.set_label(&gettext("Joining…"));
        }
        self.retry.set_sensitive(false);
        let place = calls.look_up(&info, true).await;
        if !self.window.is_visible() {
            return;
        }
        match place {
            Ok(Some(place)) => {
                self.window.close();
                return calls.place(place, &info);
            }
            Ok(None) if calls.in_call() => return self.window.close(),
            Ok(None) => {}
            Err(notice) => {
                self.end_page.set_description(Some(&notice));
                calls.notice(&notice);
            }
        }
        self.retry.set_label(&model::retry_label(info.kind));
        self.retry.set_sensitive(true);
    }

    /// Raises or lowers your hand; only in meetings and group calls, as in Teams.
    pub fn toggle_hand(&self) {
        let (meeting, up) = {
            let model = self.model.borrow();
            let meeting =
                matches!(model.info.kind, CallKind::Meeting | CallKind::Group) && model.can_react();
            (meeting, !model.own_hand)
        };
        if meeting {
            self.send(if up {
                CallCommand::RaiseHand(None)
            } else {
                CallCommand::LowerOwnHand
            });
        }
    }

    /// Asked again here: your role can change while the menu or the question is open.
    fn change_timer(&self, action: calling::MeetingTimerAction) {
        if self.model.borrow().can_edit_timer() {
            self.send(CallCommand::MeetingTimer(action));
        }
    }

    fn refresh_timer(&self) {
        let model = self.model.borrow();
        self.timer
            .refresh(model.timer.as_ref(), model.can_edit_timer());
    }

    /// Turns live captions on or off: in meetings you are in, as Rusty Teams.
    pub fn toggle_captions(&self) {
        let (allowed, on) = {
            let model = self.model.borrow();
            (model.can_caption(), model.captions.on())
        };
        if allowed {
            self.send(CallCommand::SetCaptions(!on));
        }
    }

    pub fn model(&self) -> std::cell::Ref<'_, CallModel> {
        self.model.borrow()
    }

    /// Makes this the consult call of a transfer.
    pub fn set_consult(&self, consult: Consult) {
        *self.consult.borrow_mut() = Some(consult);
        self.refresh_consult();
    }

    /// The call on hold beside this one, for the bar and the More menu.
    pub fn set_held(&self, held: Option<HeldCall>) {
        if *self.held.borrow() == held {
            return;
        }
        *self.held.borrow_mut() = held;
        self.refresh_consult();
        // Transfer needs the only call.
        self.refresh_hold();
        self.refresh_more();
    }

    pub fn consult(&self) -> Option<Consult> {
        self.consult.borrow().clone()
    }

    pub fn update_consult(&self, change: impl FnOnce(&mut Consult)) {
        if let Some(consult) = self.consult.borrow_mut().as_mut() {
            change(consult);
        }
        self.refresh_consult();
    }

    /// The held call went away: this is an ordinary call again.
    pub fn end_consult(&self) {
        self.consult.borrow_mut().take();
        self.refresh_consult();
        self.refresh_hold();
    }

    pub fn notice(&self, text: &str) {
        self.toasts
            .add_toast(adw::Toast::builder().title(text).use_markup(false).build());
    }

    /// "Your microphone is muted." with Unmute.
    fn offer_unmute(self: &Rc<Self>, text: &str) {
        let toast = adw::Toast::builder()
            .title(text)
            .use_markup(false)
            .button_label(gettext("Unmute"))
            .build();
        let weak = Rc::downgrade(self);
        toast.connect_button_clicked(move |_| {
            // Unmuted in the meantime: it stays so.
            if let Some(this) = weak.upgrade().filter(|this| this.model.borrow().muted) {
                this.toggle_mute();
            }
        });
        self.toasts.add_toast(toast);
    }

    /// To a breakout room or back, as Teams does by itself: this call ends and `CallUi` joins the
    /// other one.
    pub fn begin_move(&self, moved: calling::BreakoutMove) {
        {
            let mut model = self.model.borrow_mut();
            if model.ended()
                || model.leaving
                || model.moving.is_some()
                || model.info.kind != CallKind::Meeting
            {
                return;
            }
            model.moving = Some(crate::calls::moving(
                &model.info,
                model.main_meeting.as_ref(),
                moved,
            ));
        }
        self.send(CallCommand::Hangup);
    }

    /// Teams moves you to a room once. Missed while this call was on hold, it is offered when the
    /// call goes on: not done by itself, as the room may have closed since.
    fn offer_missed_move(self: &Rc<Self>) {
        let active = {
            let model = self.model.borrow();
            model.is_live() && model.hold == HoldState::Active
        };
        if !active
            || !self
                .calls
                .upgrade()
                .is_some_and(|calls| calls.may_move(self))
        {
            return;
        }
        let Some(name) = self.missed_room() else {
            return;
        };
        if self.missed_toast.borrow().is_some() {
            return;
        }
        // It goes by itself, or later notices would wait for it. More keeps Join.
        let toast = adw::Toast::builder()
            .title(tr!("{name} is open", name = name))
            .use_markup(false)
            .button_label(gettext("Join"))
            .action_name("call.join-room")
            .build();
        self.missed_toast.replace(Some(toast.clone()));
        self.toasts.add_toast(toast);
    }

    fn missed_room(&self) -> Option<String> {
        let missed = self.missed_move.borrow();
        missed.as_ref().map(|moved| moved.room_name.clone())
    }

    /// Teams names another room, or none: an older offer goes.
    fn miss_move(&self, moved: Option<calling::BreakoutMove>) {
        self.missed_move.replace(moved);
        let toast = self.missed_toast.borrow_mut().take();
        if let Some(toast) = toast {
            toast.dismiss();
        }
        self.refresh_more();
    }

    /// Join in the notice or in More. While the call cannot go there, the offer stays.
    fn join_missed_room(self: &Rc<Self>) {
        let may = self
            .calls
            .upgrade()
            .is_some_and(|calls| calls.may_move(self));
        let moved = self.missed_move.borrow().clone();
        if let Some(moved) = moved.filter(|_| may) {
            self.begin_move(moved);
        }
    }

    /// Demo only, as Teams would tell it.
    pub fn demo_breakout(self: &Rc<Self>) {
        let update = if self.model.borrow().main_meeting.is_some() {
            CallUpdate::State(calling::CallState::Ended {
                reason: EndReason::Remote(calling::EndKind::RoomClosed),
            })
        } else {
            CallUpdate::BreakoutMove(calling::BreakoutMove {
                room_name: "Room 1".to_owned(),
                target: crate::calls::demo::room_target(),
                returning: false,
            })
        };
        self.apply(update);
    }

    /// More › Return to Main Meeting.
    fn return_to_main_meeting(&self) {
        let target = self
            .model
            .borrow()
            .main_meeting
            .as_ref()
            .and_then(|main| main.meeting.clone());
        if let Some(target) = target {
            self.begin_move(calling::BreakoutMove {
                room_name: String::new(),
                target,
                returning: true,
            });
        }
    }

    pub fn set_main_meeting(&self, main: Option<crate::calls::CallInfo>) {
        self.model.borrow_mut().main_meeting = main;
        self.refresh_more();
    }

    pub fn hang_up(&self) {
        // Hanging up during a move leaves for good.
        {
            let mut model = self.model.borrow_mut();
            model.moving = None;
            model.leaving = true;
        }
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

    /// Push to talk: unmutes the muted call until `release_push_to_talk`. True when the call
    /// took the keys (it is still going), muted or not.
    pub fn press_push_to_talk(&self) -> bool {
        if self.ended() {
            return false;
        }
        let mut talk = self.push_to_talk.get();
        let command = {
            let model = self.model.borrow();
            talk.press(model.muted, model.can_unmute())
        };
        self.push_to_talk.set(talk);
        self.refresh_push_to_talk();
        if let Some(command) = command {
            self.send(CallCommand::Mute(command));
        }
        true
    }

    pub fn release_push_to_talk(&self) {
        let mut talk = self.push_to_talk.get();
        let command = talk.release();
        self.push_to_talk.set(talk);
        self.refresh_push_to_talk();
        if let Some(command) = command {
            self.send(CallCommand::Mute(command));
        }
    }

    /// The "Unmuted" chip, once the call says the held keys unmuted it: not while the recording
    /// notice waits to be accepted, nor on hold.
    fn refresh_push_to_talk(&self) {
        let model = self.model.borrow();
        self.push_to_talk_hint
            .set_visible(self.push_to_talk.get().is_held() && model.mic_on() && !model.held());
    }

    pub fn toggle_camera(&self) {
        if !self.ended() {
            let on = self.model.borrow().camera_on;
            self.send(CallCommand::SetCamera(!on));
        }
    }

    /// Ctrl+Shift+E: stops your share, or opens the share menu.
    pub fn toggle_share(&self) {
        if self.ended() {
            return;
        }
        if self.model.borrow().local_share.is_some() {
            self.send(CallCommand::StopShare);
        } else {
            self.window.present();
            self.share.popup();
        }
    }

    pub fn select_camera(&self, choice: DeviceChoice) {
        self.model.borrow_mut().camera = choice.clone();
        self.send(CallCommand::SelectCamera(choice));
        self.refresh_devices();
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
        // Turn incoming video off (the unstable network banner) or on again (the More menu).
        let incoming = gio::SimpleAction::new("incoming-video", Some(glib::VariantTy::BOOLEAN));
        let weak = Rc::downgrade(self);
        incoming.connect_activate(move |_, parameter| {
            if let (Some(this), Some(enabled)) = (weak.upgrade(), parameter.and_then(|v| v.get())) {
                this.send(CallCommand::SetIncomingVideo(enabled));
            }
        });
        self.actions.add_action(&incoming);
        let close_banner = gio::SimpleAction::new("close-health-banner", None);
        let weak = Rc::downgrade(self);
        close_banner.connect_activate(move |_, _| {
            if let Some(this) = weak.upgrade() {
                let shown = this.model.borrow().health.banner(this.effects_on());
                if let Some(banner) = shown {
                    this.model.borrow_mut().health.close_banner(banner);
                }
                this.refresh_health();
            }
        });
        self.actions.add_action(&close_banner);
        self.add_effect_actions();
        let admit = gio::SimpleAction::new("admit", Some(glib::VariantTy::STRING));
        let weak = Rc::downgrade(self);
        admit.connect_activate(move |_, parameter| {
            let mri = parameter.and_then(|value| value.get::<String>());
            if let (Some(this), Some(mri)) = (weak.upgrade(), mri) {
                this.send(CallCommand::Admit { mri });
            }
        });
        self.actions.add_action(&admit);
        let deny = gio::SimpleAction::new("deny", Some(glib::VariantTy::STRING));
        let weak = Rc::downgrade(self);
        deny.connect_activate(move |_, parameter| {
            let mri = parameter.and_then(|value| value.get::<String>());
            if let (Some(this), Some(mri)) = (weak.upgrade(), mri) {
                this.send(CallCommand::Deny { mri });
            }
        });
        self.actions.add_action(&deny);
        let mute = gio::SimpleAction::new("mute-person", Some(glib::VariantTy::STRING));
        let weak = Rc::downgrade(self);
        mute.connect_activate(move |_, parameter| {
            let mri = parameter.and_then(|value| value.get::<String>());
            if let (Some(this), Some(mri)) = (weak.upgrade(), mri)
                && this.model.borrow().can_manage()
            {
                this.send(CallCommand::MuteParticipant { mri });
            }
        });
        self.actions.add_action(&mute);
        let remove = gio::SimpleAction::new("remove-person", Some(glib::VariantTy::STRING));
        let weak = Rc::downgrade(self);
        remove.connect_activate(move |_, parameter| {
            let mri = parameter.and_then(|value| value.get::<String>());
            if let (Some(this), Some(mri)) = (weak.upgrade(), mri) {
                this.confirm_remove(mri);
            }
        });
        self.actions.add_action(&remove);
        let mute_all = gio::SimpleAction::new("mute-all", None);
        let weak = Rc::downgrade(self);
        mute_all.connect_activate(move |_, _| {
            if let Some(this) = weak.upgrade()
                && this.model.borrow().can_manage()
            {
                this.send(CallCommand::MuteAll);
            }
        });
        self.actions.add_action(&mute_all);
        let admit_all = gio::SimpleAction::new("admit-all", None);
        let weak = Rc::downgrade(self);
        admit_all.connect_activate(move |_, _| {
            if let Some(this) = weak.upgrade() {
                this.send(CallCommand::AdmitAll);
            }
        });
        self.actions.add_action(&admit_all);
        let raise_hand = gio::SimpleAction::new("raise-hand", None);
        let weak = Rc::downgrade(self);
        raise_hand.connect_activate(move |_, _| {
            if let Some(this) = weak.upgrade() {
                this.toggle_hand();
            }
        });
        self.actions.add_action(&raise_hand);
        let react = gio::SimpleAction::new("react", Some(glib::VariantTy::STRING));
        let weak = Rc::downgrade(self);
        react.connect_activate(move |_, parameter| {
            let reaction = parameter
                .and_then(|value| value.get::<String>())
                .and_then(|name| calling::Reaction::from_name(&name));
            if let (Some(this), Some(reaction)) = (weak.upgrade(), reaction) {
                if !this.model.borrow().can_react() {
                    return;
                }
                let shown = this.model.borrow_mut().sent_reaction(reaction.clone());
                if let model::Changed::Reaction { name, emoji } = shown {
                    this.float(&name, &emoji);
                }
                this.send(CallCommand::SendReaction(reaction, None));
            }
        });
        self.actions.add_action(&react);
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
        let weak = Rc::downgrade(self);
        let camera_toggle = gio::SimpleAction::new("camera-toggle", None);
        camera_toggle.connect_activate(move |_, _| {
            if let Some(this) = weak.upgrade() {
                this.toggle_camera();
            }
        });
        let weak = Rc::downgrade(self);
        let camera = gio::SimpleAction::new_stateful(
            "camera",
            Some(glib::VariantTy::STRING),
            &String::new().to_variant(),
        );
        camera.connect_activate(move |action, parameter| {
            let (Some(this), Some(key)) = (
                weak.upgrade(),
                parameter.and_then(|value| value.get::<String>()),
            ) else {
                return;
            };
            action.set_state(&key.to_variant());
            if let Some(calls) = this.calls.upgrade() {
                calls.set_camera(choice_from_key(&key));
            }
        });
        let weak = Rc::downgrade(self);
        let share_portal = gio::SimpleAction::new("share-portal", Some(glib::VariantTy::STRING));
        share_portal.connect_activate(move |_, parameter| {
            let Some(this) = weak.upgrade() else {
                return;
            };
            let kind = match parameter.and_then(|value| value.str()) {
                Some("window") => ShareKind::Window,
                _ => ShareKind::Screen,
            };
            this.send(CallCommand::StartPortalShare(kind));
        });
        let weak = Rc::downgrade(self);
        let share_source = gio::SimpleAction::new("share-source", Some(glib::VariantTy::UINT64));
        share_source.connect_activate(move |_, parameter| {
            let (Some(this), Some(id)) = (
                weak.upgrade(),
                parameter.and_then(|value| value.get::<u64>()),
            ) else {
                return;
            };
            let source = this
                .model
                .borrow()
                .share_sources
                .iter()
                .find(|source| source.id == id)
                .cloned();
            if let Some(source) = source {
                this.send(CallCommand::StartShare(source));
            }
        });
        let weak = Rc::downgrade(self);
        let stop_share = gio::SimpleAction::new("stop-share", None);
        stop_share.connect_activate(move |_, _| {
            if let Some(this) = weak.upgrade() {
                this.send(CallCommand::StopShare);
            }
        });
        let weak = Rc::downgrade(self);
        let hold = gio::SimpleAction::new("hold", None);
        hold.connect_activate(move |_, _| {
            if let Some(this) = weak.upgrade() {
                let held = this.model.borrow().hold == HoldState::Local;
                // On hold for another call: that decides when it ends.
                if held && this.calls.upgrade().is_some_and(|calls| calls.switching()) {
                    return;
                }
                this.send(CallCommand::Hold(!held));
            }
        });
        let weak = Rc::downgrade(self);
        let transfer = gio::SimpleAction::new("transfer", None);
        transfer.connect_activate(move |_, _| {
            if let (Some(this), Some(calls)) = (
                weak.upgrade(),
                weak.upgrade().and_then(|this| this.calls.upgrade()),
            ) {
                calls.open_transfer(&this);
            }
        });
        let weak = Rc::downgrade(self);
        let consult_resume = gio::SimpleAction::new("consult-resume", None);
        consult_resume.connect_activate(move |_, _| {
            if let Some(calls) = weak.upgrade().and_then(|this| this.calls.upgrade()) {
                calls.consult_resume();
            }
        });
        let weak = Rc::downgrade(self);
        let consult_transfer = gio::SimpleAction::new("consult-transfer", None);
        consult_transfer.connect_activate(move |_, _| {
            if let Some(calls) = weak.upgrade().and_then(|this| this.calls.upgrade()) {
                calls.consult_transfer();
            }
        });
        let weak = Rc::downgrade(self);
        let captions = gio::SimpleAction::new("captions", None);
        captions.connect_activate(move |_, _| {
            if let Some(this) = weak.upgrade() {
                this.toggle_captions();
            }
        });
        let weak = Rc::downgrade(self);
        let language = gio::SimpleAction::new_stateful(
            "caption-language",
            Some(glib::VariantTy::STRING),
            &String::new().to_variant(),
        );
        language.connect_activate(move |action, parameter| {
            let (Some(this), Some(tag)) = (
                weak.upgrade(),
                parameter.and_then(|value| value.get::<String>()),
            ) else {
                return;
            };
            this.choose_caption_language(&tag);
            action.set_state(&tag.to_variant());
        });
        let weak = Rc::downgrade(self);
        let transcript = gio::SimpleAction::new_stateful("transcript", None, &false.to_variant());
        transcript.connect_activate(move |_, _| {
            if let Some(this) = weak.upgrade() {
                this.toggle_transcript();
            }
        });
        let weak = Rc::downgrade(self);
        let start_timer = gio::SimpleAction::new("start-timer", None);
        start_timer.connect_activate(move |_, _| {
            let Some(this) = weak.upgrade() else {
                return;
            };
            let weak = weak.clone();
            timer::ask(&this.window, move |action| {
                if let Some(this) = weak.upgrade() {
                    this.change_timer(action);
                }
            });
        });
        self.actions.add_action(&start_timer);
        let weak = Rc::downgrade(self);
        let main_meeting = gio::SimpleAction::new("main-meeting", None);
        main_meeting.connect_activate(move |_, _| {
            if let Some(this) = weak.upgrade() {
                this.return_to_main_meeting();
            }
        });
        self.actions.add_action(&main_meeting);
        let weak = Rc::downgrade(self);
        let change_timer = gio::SimpleAction::new("timer", Some(glib::VariantTy::STRING));
        change_timer.connect_activate(move |_, parameter| {
            let action = parameter.and_then(|value| value.str().and_then(timer::action_from_key));
            if let (Some(this), Some(action)) = (weak.upgrade(), action) {
                this.change_timer(action);
            }
        });
        self.actions.add_action(&change_timer);
        let weak = Rc::downgrade(self);
        let record = gio::SimpleAction::new("record", Some(glib::VariantTy::STRING));
        record.connect_activate(move |_, parameter| {
            let action = parameter.and_then(|value| value.str().and_then(RecordAction::from_key));
            if let (Some(this), Some(action)) = (weak.upgrade(), action) {
                this.run_record_action(action);
            }
        });
        // Entries you may not pick show greyed out, with why under them.
        let record_blocked = gio::SimpleAction::new("record-blocked", None);
        record_blocked.set_enabled(false);
        self.actions.add_action(&record);
        self.actions.add_action(&record_blocked);
        self.actions.add_action(&captions);
        self.actions.add_action(&language);
        self.actions.add_action(&transcript);
        self.actions.add_action(&hold);
        self.actions.add_action(&transfer);
        self.actions.add_action(&consult_resume);
        self.actions.add_action(&consult_transfer);
        for (name, run) in [
            ("resume-held", CallUi::resume_held as fn(&CallUi)),
            ("leave-held", CallUi::leave_held),
        ] {
            let action = gio::SimpleAction::new(name, None);
            let weak = Rc::downgrade(self);
            action.connect_activate(move |_, _| {
                if let Some(calls) = weak.upgrade().and_then(|this| this.calls.upgrade()) {
                    run(&calls);
                }
            });
            self.actions.add_action(&action);
        }
        let join_room = gio::SimpleAction::new("join-room", None);
        let weak = Rc::downgrade(self);
        join_room.connect_activate(move |_, _| {
            if let Some(this) = weak.upgrade() {
                this.join_missed_room();
            }
        });
        self.actions.add_action(&join_room);
        let breakout_rooms = gio::SimpleAction::new("breakout-rooms", None);
        let weak = Rc::downgrade(self);
        breakout_rooms.connect_activate(move |_, _| {
            if let Some(this) = weak.upgrade() {
                this.rooms.open();
            }
        });
        self.actions.add_action(&breakout_rooms);
        let merge = gio::SimpleAction::new("merge", None);
        let weak = Rc::downgrade(self);
        merge.connect_activate(move |_, _| {
            if let Some(calls) = weak.upgrade().and_then(|this| this.calls.upgrade()) {
                calls.merge();
            }
        });
        self.actions.add_action(&merge);
        self.actions.add_action(&mute);
        self.actions.add_action(&hang_up);
        self.actions.add_action(&input);
        self.actions.add_action(&output);
        self.actions.add_action(&camera_toggle);
        self.actions.add_action(&camera);
        self.actions.add_action(&share_portal);
        self.actions.add_action(&share_source);
        self.actions.add_action(&stop_share);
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

    /// A background is on: the overloaded-computer banner can offer to turn effects off.
    fn effects_on(&self) -> bool {
        self.calls
            .upgrade()
            .is_some_and(|calls| effects::effects_on(&calls.look().pick))
    }

    /// The camera menu's Effects and Background, and the overloaded-computer banner's button.
    fn add_effect_actions(self: &Rc<Self>) {
        type Flip = fn(&mut calling::CameraEffects);
        let flips: [(&str, Flip); 4] = [
            ("effect-mirror", |effects| effects.mirror = !effects.mirror),
            ("effect-framing", |effects| {
                effects.auto_framing = !effects.auto_framing
            }),
            ("effect-brightness", |effects| {
                effects.adjust_brightness = !effects.adjust_brightness
            }),
            ("effect-soft-focus", |effects| {
                effects.soft_focus = !effects.soft_focus
            }),
        ];
        for (name, flip) in flips {
            let action = gio::SimpleAction::new_stateful(name, None, &false.to_variant());
            let weak = Rc::downgrade(self);
            action.connect_activate(move |_, _| {
                let Some(calls) = weak.upgrade().and_then(|this| this.calls.upgrade()) else {
                    return;
                };
                let mut changed = calls.look().effects;
                flip(&mut changed);
                calls.set_effects(changed);
            });
            self.actions.add_action(&action);
        }
        let background = gio::SimpleAction::new_stateful(
            "background",
            Some(glib::VariantTy::STRING),
            &"none".to_variant(),
        );
        let weak = Rc::downgrade(self);
        background.connect_activate(move |_, parameter| {
            let Some(calls) = weak.upgrade().and_then(|this| this.calls.upgrade()) else {
                return;
            };
            let pick = match parameter.and_then(|value| value.get::<String>()).as_deref() {
                Some("blur") => effects::BackgroundPick::Blur,
                _ => effects::BackgroundPick::None,
            };
            calls.set_background(pick);
        });
        self.actions.add_action(&background);
        let choose = gio::SimpleAction::new("choose-background", None);
        let weak = Rc::downgrade(self);
        choose.connect_activate(move |_, _| {
            if let Some(this) = weak.upgrade()
                && let Some(calls) = this.calls.upgrade()
            {
                calls.show_backgrounds(&this.window);
            }
        });
        self.actions.add_action(&choose);
        // More › Whiteboard and the stage's Open in Browser: the shared board, or Teams opens
        // one for the meeting (`WhiteboardUrl`), as Rusty Teams' `open_call_whiteboard`.
        let whiteboard = gio::SimpleAction::new("whiteboard", None);
        let weak = Rc::downgrade(self);
        whiteboard.connect_activate(move |_, _| {
            let Some(this) = weak.upgrade() else {
                return;
            };
            let model = this.model.borrow();
            if let Some(url) = model.whiteboard_url() {
                crate::ui::files::open_in_browser(&this.window, url);
            } else if model.can_open_whiteboard() {
                let title = model.info.sent_title();
                drop(model);
                this.send(CallCommand::OpenWhiteboard { title });
            }
        });
        self.actions.add_action(&whiteboard);
        let turn_off = gio::SimpleAction::new("turn-off-effects", None);
        let weak = Rc::downgrade(self);
        turn_off.connect_activate(move |_, _| {
            if let Some(calls) = weak.upgrade().and_then(|this| this.calls.upgrade()) {
                calls.turn_off_effects();
            }
        });
        self.actions.add_action(&turn_off);
        self.refresh_effects();
    }

    /// The camera menu shows the saved effects and background; the banner follows the background.
    pub fn refresh_effects(&self) {
        let Some(calls) = self.calls.upgrade() else {
            return;
        };
        let (look, pick) = {
            let look = calls.look();
            (look.effects, look.pick.clone())
        };
        for (name, on) in [
            ("effect-mirror", look.mirror),
            ("effect-framing", look.auto_framing),
            ("effect-brightness", look.adjust_brightness),
            ("effect-soft-focus", look.soft_focus),
        ] {
            if let Some(action) = self.action(name) {
                action.set_state(&on.to_variant());
            }
        }
        let key = match pick {
            effects::BackgroundPick::None => "none",
            effects::BackgroundPick::Blur => "blur",
            _ => "image",
        };
        if let Some(action) = self.action("background") {
            action.set_state(&key.to_variant());
        }
        self.refresh_health();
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
        let update = match update {
            CallUpdate::BreakoutRooms(result) => {
                self.rooms.settle(result);
                return false;
            }
            CallUpdate::OpenBreakoutRooms(threads) => {
                self.rooms.set_open(threads);
                return false;
            }
            update => update,
        };
        let changed = self.model.borrow_mut().apply(update);
        let both = matches!(
            changed,
            Changed::Status | Changed::People | Changed::Room | Changed::Replacement(_)
        );
        match changed {
            Changed::Nothing => {}
            Changed::HeldForSwitch => {
                if let Some(calls) = self.calls.upgrade() {
                    calls.held_for_switch(self);
                }
            }
            Changed::Merged { succeeded } => {
                if let Some(calls) = self.calls.upgrade() {
                    calls.merge_result(self, succeeded);
                }
            }
            Changed::Status => {
                self.refresh_status();
                self.refresh_people();
                self.refresh_lobby();
                self.refresh_camera();
                self.refresh_share();
                self.refresh_hold();
                self.refresh_consult();
                self.offer_missed_move();
                // Whether the others hear you also depends on the hold.
                self.refresh_mute();
                self.refresh_timer();
            }
            Changed::People => {
                self.refresh_title();
                self.refresh_people();
                self.refresh_lobby();
                self.refresh_hand();
                // Your role decides whether you may record or change the timer.
                self.refresh_more();
                self.refresh_timer();
            }
            Changed::Muted => self.refresh_mute(),
            Changed::Devices => self.refresh_devices(),
            Changed::Level => self.meter.set(self.model.borrow().local_level),
            Changed::Camera => {
                self.refresh_camera();
                self.refresh_devices();
            }
            Changed::Video => self.show_video(),
            Changed::VideoStopped(key) => self.video_stopped(&key),
            Changed::Share => {
                self.refresh_share();
                self.refresh_people();
                self.refresh_devices();
            }
            Changed::Transfer { succeeded } => {
                if let Some(calls) = self.calls.upgrade() {
                    calls.transfer_result(self, succeeded);
                }
            }
            Changed::Breakout(moved) => {
                if self
                    .calls
                    .upgrade()
                    .is_some_and(|calls| calls.may_move(self))
                {
                    self.begin_move(moved);
                } else {
                    // Back to the main meeting is in the More menu.
                    let room = Some(moved).filter(|moved| !moved.returning);
                    self.miss_move(room);
                }
            }
            Changed::Room => self.refresh_more(),
            Changed::Replacement(replacement) => {
                self.update_consult(|consult| consult.replacement = Some(replacement));
            }
            Changed::Notice(text) => {
                if text == calling::notices::SPEAKING_WHILE_MUTED_NOTICE {
                    self.offer_unmute(&model::notice_text(&text));
                } else {
                    self.notice(&model::notice_text(&text));
                }
                if text == calling::notices::CONSENT_FIRST_NOTICE {
                    self.refresh_consent();
                }
            }
            Changed::Captions => {
                let failed = matches!(self.model.borrow().captions.state, CaptionState::Failed(_));
                if failed {
                    self.toasts.add_toast(adw::Toast::new(&captions::failed()));
                }
                self.send_ready_caption_language();
                self.refresh_more();
                self.refresh_captions();
            }
            Changed::Caption(place) => {
                self.refresh_captions();
                self.sync_transcript(Some(place));
            }
            Changed::Recording => {
                self.refresh_recording();
                self.refresh_more();
            }
            Changed::Consent => self.refresh_consent(),
            Changed::Health => self.refresh_health(),
            Changed::WhiteboardUrl(url) => crate::ui::files::open_in_browser(&self.window, &url),
            Changed::Hand => self.refresh_hand(),
            Changed::Timer => {
                self.refresh_timer();
                self.refresh_more();
            }
            Changed::Chat => self.refresh_chat(),
            Changed::Reaction { name, emoji } => self.float(&name, &emoji),
            Changed::Ended(reason) => {
                self.finish(reason);
                return true;
            }
        }
        // What the open call offers for the one on hold depends on both.
        if both {
            self.rooms.refresh();
            if let Some(calls) = self.calls.upgrade() {
                calls.refresh_held();
            }
        }
        false
    }

    /// The Chat button shows when the call has a chat to show; a meeting's own chat, once
    /// known, replaces the one it started from.
    fn refresh_chat(&self) {
        let target = self.chat_target();
        self.chat_button.set_visible(target.is_some());
        if target.is_none() {
            self.chat_button.set_active(false);
        }
        if let Some(target) = target
            && let Some(chat) = self.chat.borrow().as_ref()
            && let Some(open) = chat.target()
            && open != target
        {
            chat.open(target);
        }
    }

    /// The shared screen's own window closes and the share comes back to the stage, before
    /// this window hides (a call put on hold to consult first).
    pub fn bring_back_share(&self) {
        self.share_stage.bring_back();
    }

    /// The panel is open on that chat in the active call window: it counts as seen.
    pub fn showing_chat(&self, conversation_id: &str) -> bool {
        self.window.is_visible()
            && self.window.is_active()
            && self.chat_split.shows_sidebar()
            && self.panel_stack.visible_child_name().as_deref() == Some("chat")
            && self.panel_chat().as_deref() == Some(conversation_id)
    }

    /// The chat the panel holds, while the call lasts.
    pub fn panel_chat(&self) -> Option<String> {
        if self.ended() {
            return None;
        }
        let chat = self.chat.borrow();
        chat.as_ref()?.target().map(|target| target.id)
    }

    pub fn set_chat_typing(&self, label: Option<&str>) {
        if let Some(chat) = self.chat.borrow().as_ref() {
            chat.set_typing(label);
        }
    }

    /// A message from the panel failed: it comes back there, with its files, and the call
    /// window says so. False when the panel does not hold that chat.
    pub fn restore_unsent(
        &self,
        conversation_id: &str,
        body: &crate::backend::Body,
        files: Vec<crate::attachment::Attachment>,
        error: &str,
    ) -> bool {
        if self.panel_chat().as_deref() != Some(conversation_id) {
            return false;
        }
        if let Some(chat) = self.chat.borrow().as_ref() {
            chat.restore_unsent(conversation_id, body, files);
        }
        self.chat_button.set_active(true);
        self.toasts.add_toast(
            adw::Toast::builder()
                .title(tr!("Message not sent: {error}", error = error))
                .use_markup(false)
                .timeout(6)
                .build(),
        );
        true
    }

    /// Marks the panel's chat read when it is in view at its newest message, as the main
    /// window does for its own.
    fn mark_chat_read(&self) {
        let Some(id) = self.panel_chat() else {
            return;
        };
        let at_bottom = self
            .chat
            .borrow()
            .as_ref()
            .is_some_and(|chat| chat.at_bottom());
        let store = &self.context.backend.store;
        let unread = store
            .chat(&id)
            .ok()
            .flatten()
            .is_some_and(|chat| chat.unread);
        let kept = self.context.keeps_unread(&id);
        if self.showing_chat(&id) && at_bottom && unread && !kept {
            self.context.backend.send(Command::MarkRead(id));
        }
    }

    /// A channel meeting's chat is in its channel, as Rusty Teams' `CallChatTarget` tells:
    /// signaling can name a flat meeting chat (`19:meeting_…`) instead.
    fn is_channel(&self, id: &str) -> bool {
        let store = &self.context.backend.store;
        !id.starts_with("19:meeting_")
            && (id.ends_with("@thread.tacv2") || store.channel(id).ok().flatten().is_some())
    }

    /// The chat beside the call. In a channel it is the reply thread of the meeting's post, where
    /// Rusty Teams sends it (fae4db5c): the post the join link or Teams' meeting names (the
    /// meeting's `message_id`). A channel meeting without one has no chat, as Rusty Teams'
    /// `CallChatTarget::resolve`: a message there would be a new post, or a reply under another
    /// meeting's post.
    fn chat_target(&self) -> Option<Target> {
        let (id, title, named) = {
            let model = self.model.borrow();
            let id = model.chat_id()?;
            let anchor = model
                .info
                .meeting
                .as_ref()
                .filter(|meeting| meeting.thread_id == id)
                .and_then(|meeting| meeting.message_id.clone());
            let named = model.info.thread_root.clone().or(anchor);
            (id, model.info.shown_title(), named)
        };
        let channel = self.is_channel(&id);
        let thread_root = if channel {
            Some(named.filter(|root| !root.trim().is_empty() && root != "0")?)
        } else {
            None
        };
        Some(Target {
            id,
            title,
            subtitle: String::new(),
            channel,
            thread_root,
        })
    }

    /// Opens the chat in the panel the first time it is shown.
    fn show_chat(&self) {
        if self.chat.borrow().is_some() {
            return;
        }
        let Some(target) = self.chat_target() else {
            return;
        };
        let chat = Conversation::new(self.context.clone());
        self.chat_view.set_content(Some(&chat.widget));
        chat.open(target);
        *self.chat.borrow_mut() = Some(chat);
    }

    /// Meet Now in this channel joined without a post: whether the call waits for it.
    pub fn awaits_post(&self, conversation_id: &str) -> bool {
        self.model
            .borrow()
            .info
            .meeting
            .as_ref()
            .is_some_and(|meeting| {
                meeting.thread_id == conversation_id && meeting.message_id.is_none()
            })
    }

    /// The channel's live meeting appeared: when it is the one this call started, its post
    /// anchors the meeting, so Chat opens its replies and Rejoin joins it again instead of
    /// starting another (`calls::meeting::started_post`).
    pub fn anchor_started_meeting(&self, meeting: &calling::meeting::LiveMeeting) {
        {
            let mut model = self.model.borrow_mut();
            let Some(target) = model.info.meeting.as_mut() else {
                return;
            };
            let Some(post) = crate::calls::meeting::started_post(target, meeting) else {
                return;
            };
            target.message_id = Some(post);
        }
        self.refresh_chat();
    }

    /// New or changed messages: the panel reads them again when they are its chat's.
    pub fn chat_changed(&self, conversation_id: &str) {
        if let Some(chat) = self.chat.borrow().as_ref()
            && chat
                .target()
                .is_some_and(|target| target.id == conversation_id)
        {
            chat.reload();
        }
        self.mark_chat_read();
    }

    pub fn shows_chat(&self, conversation_id: &str) -> bool {
        self.chat
            .borrow()
            .as_ref()
            .and_then(|chat| chat.target())
            .is_some_and(|target| target.id == conversation_id)
    }

    pub fn read_pins(&self) {
        if let Some(chat) = self.chat.borrow().as_ref() {
            chat.read_pins();
        }
    }

    pub fn marks_changed(&self) {
        if let Some(chat) = self.chat.borrow().as_ref() {
            chat.reload();
        }
    }

    pub fn redraw_chat(&self) {
        if let Some(chat) = self.chat.borrow().as_ref() {
            chat.redraw();
        }
    }

    pub fn clock_changed(&self) {
        if let Some(chat) = self.chat.borrow().as_ref() {
            chat.clock_changed();
        }
    }

    /// The lobby bar, and a toast for each person who just started waiting there.
    fn refresh_lobby(&self) {
        let guests = self.model.borrow().lobby_guests();
        let mut seen = self.lobby_seen.take();
        seen.retain(|(mri, toast)| {
            let waiting = guests.iter().any(|(guest, _)| guest == mri);
            if !waiting {
                toast.dismiss();
            }
            waiting
        });
        for (mri, name) in &guests {
            if !seen.iter().any(|(known, _)| known == mri) {
                let toast = adw::Toast::builder()
                    .title(tr!("{name} is waiting in the lobby", name = name))
                    .use_markup(false)
                    .build();
                self.toasts.add_toast(toast.clone());
                seen.push((mri.clone(), toast));
            }
        }
        *self.lobby_seen.borrow_mut() = seen;
        if *self.lobby_rows.borrow() == guests {
            return;
        }
        self.lobby_rows.replace(guests.clone());
        self.lobby_list.remove_all();
        for (mri, name) in &guests {
            let row = adw::ActionRow::builder()
                .title(name)
                .use_markup(false)
                .build();
            let deny = gtk::Button::builder()
                .label(gettext("Deny"))
                .valign(gtk::Align::Center)
                .action_name("call.deny")
                .action_target(&mri.to_variant())
                .build();
            let admit = gtk::Button::builder()
                .label(gettext("Admit"))
                .valign(gtk::Align::Center)
                .action_name("call.admit")
                .action_target(&mri.to_variant())
                .css_classes(["suggested-action"])
                .build();
            row.add_suffix(&deny);
            row.add_suffix(&admit);
            self.lobby_list.append(&row);
        }
        self.lobby_title
            .set_label(&tr!("Waiting in the lobby ({count})", count = guests.len()));
        self.lobby_admit_all.set_visible(guests.len() > 1);
        self.lobby_bar.set_visible(!guests.is_empty());
    }

    fn refresh_hand(&self) {
        let up = self.model.borrow().own_hand;
        // Your hand is up: the button stays lit until you lower it, as in Teams.
        if up {
            self.hand_button.add_css_class("suggested-action");
        } else {
            self.hand_button.remove_css_class("suggested-action");
        }
        self.hand_button
            .update_state(&[gtk::accessible::State::Pressed(if up {
                gtk::AccessibleTristate::True
            } else {
                gtk::AccessibleTristate::False
            })]);
        let (label, tooltip) = if up {
            (
                gettext("Lower Your Hand"),
                gettext("Lower Your Hand (Ctrl+Shift+K)"),
            )
        } else {
            (
                gettext("Raise Your Hand"),
                gettext("Raise Your Hand (Ctrl+Shift+K)"),
            )
        };
        self.hand_button.set_tooltip_text(Some(&tooltip));
        self.hand_button
            .update_property(&[gtk::accessible::Property::Label(&label)]);
    }

    /// "👏 Mei Lin" over the stage for a few seconds.
    fn float(&self, name: &str, emoji: &str) {
        // One at a time per person, as Rusty Teams: a new one replaces theirs.
        let key = format!("reaction-{name}");
        let mut child = self.floating.first_child();
        while let Some(shown) = child {
            child = shown.next_sibling();
            if shown.widget_name() == key {
                self.floating.remove(&shown);
            }
        }
        let label = gtk::Label::builder()
            .label(format!("{emoji} {name}"))
            .name(key.as_str())
            .css_classes(["call-floating-reaction"])
            .build();
        self.floating.append(&label);
        let (floating, label) = (self.floating.downgrade(), label.downgrade());
        glib::timeout_add_seconds_local_once(REACTION_SECONDS, move || {
            if let (Some(floating), Some(label)) = (floating.upgrade(), label.upgrade()) {
                floating.remove(&label);
            }
        });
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
                if let Some(timer) = &model.timer {
                    this.timer.tick(timer);
                    if this
                        .timer
                        .rings(timer, calling::meeting_timer::now_epoch_ms())
                    {
                        let output = this.calls.upgrade().map(|calls| calls.output());
                        *this.chime.borrow_mut() =
                            output.and_then(|output| Player::play(Tone::TimerOver, &output));
                    }
                }
                glib::ControlFlow::Continue
            });
            *self.ticker.borrow_mut() = Some(source);
        }
        let live = self.model.borrow().can_react();
        for name in ["raise-hand", "react"] {
            if let Some(action) = self.action(name) {
                action.set_enabled(live);
            }
        }
        let playing = self.ringback.borrow().is_some();
        if ringing && !playing {
            *self.ringback.borrow_mut() = Player::play(Tone::Ringback, &output);
        } else if !ringing && playing {
            self.ringback.borrow_mut().take();
        }
    }

    /// Removing someone is final: ask first, as the GNOME HIG wants for destructive actions.
    fn confirm_remove(self: &Rc<Self>, mri: String) {
        let model = self.model.borrow();
        if !model.can_manage() {
            return;
        }
        let name = model.name_of(&mri);
        drop(model);
        let alert = adw::AlertDialog::new(
            Some(&tr!("Remove {name} From the Meeting?", name = name)),
            Some(&gettext(
                "They leave the call and can only come back if they join again.",
            )),
        );
        alert.add_response("cancel", &gettext("Cancel"));
        alert.add_response("remove", &gettext("Remove"));
        alert.set_response_appearance("remove", adw::ResponseAppearance::Destructive);
        alert.set_default_response(Some("cancel"));
        alert.set_close_response("cancel");
        let weak = Rc::downgrade(self);
        alert.connect_response(Some("remove"), move |_, _| {
            if let Some(this) = weak.upgrade()
                && this.model.borrow().can_manage()
            {
                this.send(CallCommand::RemoveParticipant { mri: mri.clone() });
            }
        });
        alert.present(Some(&self.window));
    }

    /// Measures before every layout how much room the call and the panel need: names, files in
    /// the chat, the text size and the language change it.
    fn follow_width(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.window.connect_realize(move |window| {
            let (weak, Some(clock)) = (weak.clone(), window.frame_clock()) else {
                return;
            };
            clock.connect_before_paint(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.fit_width();
                }
            });
        });
        let weak = Rc::downgrade(self);
        self.tight.connect_apply(move |_| {
            if let Some(this) = weak.upgrade() {
                this.is_tight.set(true);
                this.refresh_people();
            }
        });
        let weak = Rc::downgrade(self);
        self.tight.connect_unapply(move |_| {
            if let Some(this) = weak.upgrade() {
                this.is_tight.set(false);
                this.refresh_people();
            }
        });
    }

    fn fit_width(&self) {
        let least = |widget: &gtk::Widget| widget.measure(gtk::Orientation::Horizontal, -1).0;
        let count = self.tiles.borrow().len();
        let content = self.model.borrow().content_on_stage();
        // The people with large tiles, where there is room for them, and with small ones.
        let people = least(self.scroller.upcast_ref());
        let [large, small] = [false, true].map(|tight| match count {
            0 => people,
            _ => people - self.tile_size.get().0 + tile_size(count, content, tight).0,
        });
        // What the bars around the people need shows only when it is more than the people do.
        let call = self.chat_split.content().map_or(0, |call| least(&call));
        let bars = if call > people { call } else { 0 };
        let panel = adw::LengthUnit::Sp.to_px(
            self.chat_split.min_sidebar_width(),
            Some(&self.window.settings()),
        );
        let panel = least(self.panel_stack.upcast_ref()).max(panel.ceil() as i32);
        for (breakpoint, needed) in [
            (&self.narrow, large.max(bars) + panel),
            (&self.tight, large),
        ] {
            let condition = up_to(needed - 1);
            if breakpoint.condition().map(|old| old.to_str()) != Some(condition.to_str()) {
                breakpoint.set_condition(Some(&condition));
            }
        }
        // Larger text or longer words need more than a phone's width. The window's width includes
        // the frame it draws where nothing draws shadows.
        let frame = self
            .window
            .compute_bounds(&self.window)
            .map_or(0, |bounds| {
                bounds.width().ceil() as i32 - self.window.width()
            });
        let width = (small.max(bars).max(panel) + frame).max(LEAST_WINDOW_WIDTH);
        if self.window.width_request() != width {
            self.window.set_width_request(width);
        }
    }

    /// A 1:1 call that others came into has another name and chat from then on.
    fn refresh_title(&self) {
        let title = self.model.borrow().info.shown_title();
        if self.title.title() == title {
            return;
        }
        self.window.set_title(Some(&title));
        self.title.set_title(&title);
        self.chat_title.set_subtitle(&title);
        self.refresh_chat();
        self.refresh_more();
    }

    fn refresh_people(&self) {
        let model = self.model.borrow();
        self.mute_everyone.set_visible(model.can_mute_everyone());
        let tiles = model.tiles();
        let content = model.content_on_stage();
        self.empty_room
            .set_visible(model.info.is_group_room() && tiles.is_empty());
        drop(model);
        let mut shown = self.tiles.borrow_mut();
        let size = tile_size(tiles.len(), content, self.is_tight.get());
        let same_people = self.tile_size.get() == size
            && shown.len() == tiles.len()
            && shown
                .iter()
                .zip(&tiles)
                .all(|((old, _), new)| old.mri == new.mri && old.name == new.name);
        if same_people {
            for ((old, widgets), new) in shown.iter_mut().zip(tiles) {
                Self::update_tile(widgets, &new);
                *old = new;
            }
        } else {
            // Someone came or left: the keyboard stays on the Options button it was on.
            let focused = shown
                .iter()
                .find(|(_, widgets)| widgets.menu.focus_child().is_some())
                .map(|(tile, _)| tile.mri.clone());
            while let Some(child) = self.people.first_child() {
                self.people.remove(&child);
            }
            // As many columns as people, up to four (a strip of up to six under a shared
            // screen), so a single person sits in the middle.
            let columns = if content { 6 } else { 4 };
            self.people
                .set_max_children_per_line(tiles.len().clamp(1, columns) as u32);
            self.tile_size.set(size);
            *shown = tiles
                .into_iter()
                .map(|tile| {
                    let (widget, widgets) = self.tile_widget(&tile, size);
                    self.people.append(
                        &gtk::FlowBoxChild::builder()
                            .focusable(false)
                            .child(&widget)
                            .build(),
                    );
                    Self::update_tile(&widgets, &tile);
                    if focused.as_ref() == Some(&tile.mri) {
                        widgets.menu.grab_focus();
                    }
                    (tile, widgets)
                })
                .collect();
        }
        drop(shown);
        self.sync_video_wants();
    }

    /// Tells the engine whose video to receive, when that changed.
    fn sync_video_wants(&self) {
        let wants = self.model.borrow().video_wants();
        if *self.sent_wants.borrow() != wants {
            self.send(CallCommand::SetVideoWants(wants.clone()));
            *self.sent_wants.borrow_mut() = wants;
        }
    }

    fn tile_widget(
        &self,
        tile: &Tile,
        (width, height, size): (i32, i32, i32),
    ) -> (gtk::Box, TileWidgets) {
        let avatar = self
            .context
            .avatar(tile.user_id.as_deref(), &tile.name, size);
        let ring = gtk::Box::builder()
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .css_classes(["speaking-ring"])
            .build();
        ring.append(&avatar);
        let picture = gtk::Picture::builder()
            .content_fit(gtk::ContentFit::Cover)
            .build();
        let stack = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::Crossfade)
            .build();
        stack.add_named(&ring, Some("avatar"));
        stack.add_named(&picture, Some("video"));
        // Audio tiles keep the size of video tiles, so nothing jumps when a camera comes on.
        let media = gtk::Overlay::builder()
            .halign(gtk::Align::Center)
            .width_request(width)
            .height_request(height)
            .overflow(gtk::Overflow::Hidden)
            .css_classes(["call-media"])
            .child(&stack)
            .build();
        // The name plate, as in Teams: microphone and sharing state next to the name.
        let muted = gtk::Image::builder()
            .icon_name("microphone-disabled-symbolic")
            .tooltip_text(pgettext("microphone", "Muted"))
            .css_classes(["dimmed"])
            .build();
        let sharing = gtk::Image::builder()
            .icon_name("screen-shared-symbolic")
            .tooltip_text(gettext("Sharing"))
            .css_classes(["dimmed"])
            .build();
        let name = gtk::Label::builder()
            .label(&tile.name)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .max_width_chars(18)
            .css_classes([if size >= 96 { "title-4" } else { "heading" }])
            .build();
        let plate = gtk::Box::builder()
            .spacing(6)
            .halign(gtk::Align::Center)
            .build();
        plate.append(&muted);
        plate.append(&sharing);
        plate.append(&name);
        let caption = gtk::Label::builder().css_classes(["dimmed"]).build();
        let widget = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .css_classes(["call-tile"])
            .build();
        // Moderation sits in the corner of the picture, only for those who may.
        let menu = gtk::MenuButton::builder()
            .icon_name("view-more-symbolic")
            .tooltip_text(gettext("Options"))
            .halign(gtk::Align::End)
            .valign(gtk::Align::Start)
            .margin_top(6)
            .margin_end(6)
            .visible(false)
            .css_classes(["circular"])
            .build();
        // The dark style goes on the button only: on the menu button, its menu would take it too.
        // The button is what takes the focus: "Options", described by the person's name, so a
        // screen reader tells the tiles apart.
        if let Some(button) = menu.first_child() {
            button.add_css_class("osd");
            button.update_property(&[gtk::accessible::Property::Description(&tile.name)]);
        }
        media.add_overlay(&menu);
        widget.append(&sized(media.upcast_ref(), width, height));
        widget.append(&plate);
        widget.append(&caption);
        (
            widget,
            TileWidgets {
                media,
                stack,
                picture,
                ring,
                muted,
                sharing,
                caption,
                menu,
                menu_built: Cell::new((false, false)),
                showing_video: Cell::new(false),
            },
        )
    }

    fn update_tile(widgets: &TileWidgets, tile: &Tile) {
        if tile.speaking {
            widgets.ring.add_css_class("speaking");
            widgets.media.add_css_class("speaking");
        } else {
            widgets.ring.remove_css_class("speaking");
            widgets.media.remove_css_class("speaking");
        }
        let moderation = (tile.can_mute, tile.can_remove);
        widgets.menu.set_visible(tile.can_mute || tile.can_remove);
        if widgets.menu_built.replace(moderation) != moderation {
            let menu = gio::Menu::new();
            let mri = tile.mri.to_variant();
            if tile.can_mute {
                let item = gio::MenuItem::new(Some(gettext("Mute").as_str()), None);
                item.set_action_and_target_value(Some("call.mute-person"), Some(&mri));
                menu.append_item(&item);
            }
            if tile.can_remove {
                let item = gio::MenuItem::new(Some(gettext("Remove From Meeting…").as_str()), None);
                item.set_action_and_target_value(Some("call.remove-person"), Some(&mri));
                menu.append_item(&item);
            }
            widgets.menu.set_menu_model(Some(&menu));
        }
        widgets.muted.set_visible(tile.muted);
        widgets.sharing.set_visible(tile.sharing);
        // A raised hand shows under the name with its place in the queue, as in Teams.
        let caption = tile
            .caption
            .clone()
            .or_else(|| tile.hand.map(|place| format!("\u{270B} {place}")));
        widgets
            .caption
            .set_label(caption.as_deref().unwrap_or_default());
        widgets.caption.set_visible(caption.is_some());
        if !tile.video {
            Self::show_avatar(widgets);
        }
    }

    fn show_avatar(widgets: &TileWidgets) {
        widgets.showing_video.set(false);
        widgets.stack.set_visible_child_name("avatar");
        widgets.media.remove_css_class("video");
        widgets.picture.set_paintable(None::<&gdk::Paintable>);
    }

    /// New pictures from the call's video hub: people's cameras, your own, a shared screen.
    fn show_video(&self) {
        for (key, picture) in self.video.drain() {
            let Some(texture) = texture(picture) else {
                continue;
            };
            match key {
                VideoKey::Person(mri) => {
                    let tiles = self.tiles.borrow();
                    let Some((tile, widgets)) = tiles.iter().find(|(tile, _)| tile.mri == mri)
                    else {
                        continue;
                    };
                    if !tile.video {
                        continue;
                    }
                    widgets.picture.set_paintable(Some(&texture));
                    if !widgets.showing_video.replace(true) {
                        widgets.stack.set_visible_child_name("video");
                        widgets.media.add_css_class("video");
                    }
                }
                VideoKey::LocalCamera => {
                    if self.model.borrow().camera_on {
                        self.self_view.set_paintable(Some(&texture));
                        self.self_view.set_visible(true);
                    }
                }
                VideoKey::Screen => {
                    if self.model.borrow().content_on_stage() {
                        self.share_stage.set_paintable(Some(&texture));
                    }
                }
                VideoKey::LocalScreen => {}
            }
        }
    }

    fn video_stopped(&self, key: &VideoKey) {
        match key {
            VideoKey::Person(mri) => {
                if let Some((_, widgets)) = self
                    .tiles
                    .borrow()
                    .iter()
                    .find(|(tile, _)| &tile.mri == mri)
                {
                    Self::show_avatar(widgets);
                }
            }
            VideoKey::LocalCamera => {
                self.self_view.set_visible(false);
                self.self_view.set_paintable(None::<&gdk::Paintable>);
            }
            VideoKey::Screen => self.share_stage.set_paintable(None::<&gdk::Paintable>),
            VideoKey::LocalScreen => {}
        }
    }

    fn refresh_camera(&self) {
        let model = self.model.borrow();
        let on = model.camera_on;
        let (icon, tooltip) = if on {
            (
                "camera-web-symbolic",
                gettext("Turn Camera Off (Ctrl+Shift+O)"),
            )
        } else {
            (
                "camera-disabled-symbolic",
                gettext("Turn Camera On (Ctrl+Shift+O)"),
            )
        };
        self.camera.set_icon_name(icon);
        self.camera.set_tooltip_text(Some(&tooltip));
        // The split button's own name is its arrow's ("Camera") otherwise.
        self.camera
            .upcast_ref::<gtk::Widget>()
            .update_property(&[gtk::accessible::Property::Label(&tooltip)]);
        if !on {
            self.self_view.set_visible(false);
            self.self_view.set_paintable(None::<&gdk::Paintable>);
        }
    }

    fn refresh_hold(&self) {
        let model = self.model.borrow();
        let local = model.hold == HoldState::Local;
        match model.hold {
            HoldState::Active if model.lobby => self.stage_stack.set_visible_child_name("lobby"),
            HoldState::Active => self.stage_stack.set_visible_child_name("call"),
            HoldState::Local | HoldState::Remote => {
                self.held_page.set_title(&if local {
                    model::on_hold()
                } else {
                    model::you_on_hold()
                });
                self.resume.set_visible(local);
                self.stage_stack.set_visible_child_name("held");
            }
        }
        let consulting = self.consult.borrow().is_some() || self.held.borrow().is_some();
        if let Some(action) = self.action("hold") {
            action.set_enabled(model.can_hold() || model.can_resume());
        }
        if let Some(action) = self.action("transfer") {
            action.set_enabled(model.can_transfer() && !consulting);
        }
        drop(model);
        self.refresh_more();
        self.refresh_push_to_talk();
    }

    /// The header's call health and the unstable network banner, after a measurement; the More
    /// menu offers Turn on incoming video while it is off.
    fn refresh_health(&self) {
        let model = self.model.borrow();
        // Rusty Teams names the other person of a 1:1 call ("Media: direct to …").
        let peer = model
            .peer()
            .map_or_else(|| model.info.shown_title(), |tile| tile.name);
        self.health.refresh(&model.health, self.effects_on(), &peer);
        drop(model);
        self.refresh_more();
    }

    /// The More menu, as Rusty Teams' (`more_menu` in `call_organizer.rs`): Hold, Record and
    /// Transcribe and Transfer in a 1:1 call; Record and Transcribe, live captions, their spoken
    /// language and the transcript in a meeting; Record and Transcribe in a group call. Built
    /// again only when what it shows changed, so an open menu stays open while people talk.
    fn refresh_more(&self) {
        let model = self.model.borrow();
        let shown = MoreMenu {
            kind: model.info.kind,
            held: model.hold == HoldState::Local,
            captions_on: model.captions.on(),
            record: recording::record_menu(&model),
            incoming_off: !model.health.incoming_video,
            whiteboard: model.can_open_whiteboard(),
            timer: model.can_edit_timer() && model.timer.is_none(),
            room: model
                .main_meeting
                .as_ref()
                .is_some_and(|main| main.meeting.is_some()),
            breakout_rooms: model.can_manage_rooms(),
            missed_room: self.missed_room(),
            merge: self
                .held
                .borrow()
                .as_ref()
                .filter(|held| held.merging || held.can_merge)
                .map(|held| held.merging),
        };
        let live = model.can_caption();
        drop(model);
        for name in ["captions", "caption-language", "transcript"] {
            if let Some(action) = self.action(name) {
                action.set_enabled(live);
            }
        }
        if self.more_built.borrow().as_ref() == Some(&shown) {
            return;
        }
        self.more.set_visible(match shown.kind {
            CallKind::Direct | CallKind::Meeting => true,
            CallKind::Group => {
                shown.record != RecordMenu::Hidden || shown.incoming_off || shown.merge.is_some()
            }
            CallKind::Test => shown.incoming_off,
        });
        let section = gio::Menu::new();
        let mut reasons = Vec::new();
        match shown.kind {
            CallKind::Direct => {
                section.append(
                    Some(&if shown.held {
                        gettext("Resume")
                    } else {
                        gettext("Hold")
                    }),
                    Some("call.hold"),
                );
                append_record(&section, &shown.record, &mut reasons);
                section.append(Some(gettext("Transfer…").as_str()), Some("call.transfer"));
            }
            CallKind::Meeting => {
                if let Some(name) = &shown.missed_room {
                    section.append(
                        Some(&tr!("Join {name}", name = name)),
                        Some("call.join-room"),
                    );
                }
                if shown.breakout_rooms {
                    section.append(
                        Some(&gettext("Breakout Rooms")),
                        Some("call.breakout-rooms"),
                    );
                }
                if shown.room {
                    section.append(
                        Some(&gettext("Return to Main Meeting")),
                        Some("call.main-meeting"),
                    );
                }
                append_record(&section, &shown.record, &mut reasons);
                let label = if shown.captions_on {
                    captions::turn_off()
                } else {
                    captions::turn_on()
                };
                section.append(Some(&label), Some("call.captions"));
                let languages = gio::Menu::new();
                for (tag, name, _) in SPOKEN_LANGUAGES {
                    let item = gio::MenuItem::new(Some(name), None);
                    item.set_action_and_target_value(
                        Some("call.caption-language"),
                        Some(&tag.to_variant()),
                    );
                    languages.append_item(&item);
                }
                section.append_submenu(Some(&gettext("Spoken Language")), &languages);
                section.append(
                    Some(gettext("Show Transcript").as_str()),
                    Some("call.transcript"),
                );
                if shown.whiteboard {
                    // Rusty Teams' `calls.model.whiteboard`.
                    section.append(Some(&gettext("Whiteboard")), Some("call.whiteboard"));
                }
                if shown.timer {
                    section.append(Some(&gettext("Timer…")), Some("call.start-timer"));
                }
            }
            CallKind::Group => append_record(&section, &shown.record, &mut reasons),
            CallKind::Test => {}
        }
        if let Some(merging) = shown.merge {
            let label = if merging {
                gettext("Merging Calls…")
            } else {
                gettext("Merge Calls")
            };
            section.append(Some(&label), Some("call.merge"));
        }
        if shown.incoming_off {
            let item = gio::MenuItem::new(Some(&health::turn_on_incoming()), None);
            item.set_action_and_target_value(Some("call.incoming-video"), Some(&true.to_variant()));
            section.append_item(&item);
        }
        let menu = gio::Menu::new();
        menu.append_section(None, &section);
        self.more_popover.set_menu_model(Some(&menu));
        let checks = shown.kind == CallKind::Meeting;
        for (id, blocked, first_page) in reasons {
            let indent = if first_page && checks {
                CHECK_INDENT
            } else {
                0
            };
            self.more_popover
                .add_child(&reason_row(blocked, indent), &id);
        }
        *self.more_built.borrow_mut() = Some(shown);
    }

    /// Your org's recording policy, once read: until then everything is allowed, as in Rusty
    /// Teams.
    pub fn set_recording_policy(&self, policy: teams_core::RecordingPolicy) {
        self.model.borrow_mut().recording_policy = policy;
        self.refresh_more();
    }

    pub fn set_own_tenant(&self, tenant: Option<String>) {
        if self.model.borrow().own_tenant == tenant {
            return;
        }
        self.model.borrow_mut().own_tenant = tenant;
        self.refresh_more();
    }

    /// A start goes at once; a stop asks first, as in Rusty Teams (`confirm_record_action`).
    fn run_record_action(self: &Rc<Self>, action: RecordAction) {
        if !recording::action_allowed(&self.model.borrow(), action) {
            return;
        }
        let Some(title) = action.confirm_title() else {
            self.send_record(action);
            return;
        };
        let alert = adw::AlertDialog::new(Some(&gettext(title)), Some(&recording::stop_detail()));
        alert.add_response("cancel", &gettext("Cancel"));
        alert.add_response("stop", &gettext("Stop"));
        alert.set_response_appearance("stop", adw::ResponseAppearance::Destructive);
        alert.set_default_response(Some("cancel"));
        alert.set_close_response("cancel");
        let weak = Rc::downgrade(self);
        alert.connect_response(Some("stop"), move |_, _| {
            if let Some(this) = weak.upgrade() {
                this.send_record(action);
            }
        });
        alert.present(Some(&self.window));
    }

    fn send_record(&self, action: RecordAction) {
        let model = self.model.borrow();
        if !recording::action_allowed(&model, action) {
            return;
        }
        let command = match action {
            RecordAction::Start(kind) => CallCommand::StartRecording {
                kind,
                title: model.info.sent_title(),
                language: model.captions.spoken_language(),
            },
            RecordAction::Stop(scope) => CallCommand::StopRecording { scope },
        };
        drop(model);
        self.send(command);
    }

    fn choose_caption_language(&self, tag: &str) {
        let on = {
            let mut model = self.model.borrow_mut();
            if !model.can_caption() {
                return;
            }
            model.captions.choose_language(tag);
            model.captions.on()
        };
        if !on {
            self.send(CallCommand::SetCaptions(true));
        }
        self.send_ready_caption_language();
    }

    /// The spoken language picked goes to the engine once the captions are on.
    fn send_ready_caption_language(&self) {
        let language = self.model.borrow_mut().captions.take_ready_language();
        if let Some(language) = language {
            self.send(CallCommand::SetCaptionLanguage(language));
        }
    }

    /// The band shows the newest caption lines, fading out four seconds after their last
    /// words, or that the captions start. While lines show it looks again every moment.
    fn refresh_captions(self: &Rc<Self>) {
        let model = self.model.borrow();
        let lines = model.captions.visible(Instant::now());
        for (index, (row, speaker, text)) in self.caption_rows.iter().enumerate() {
            match lines.get(index) {
                Some((line, opacity)) => {
                    speaker.set_label(&format!("{}:", line.speaker));
                    text.set_label(&line.text);
                    row.set_opacity(*opacity);
                    row.set_visible(true);
                }
                None => row.set_visible(false),
            }
        }
        let starting = model.captions.state == CaptionState::Starting;
        self.caption_hint.set_visible(starting && lines.is_empty());
        self.captions_band
            .set_visible(!lines.is_empty() || starting);
        let showing = !lines.is_empty();
        drop(model);
        if showing && self.caption_ticker.borrow().is_none() {
            let weak = Rc::downgrade(self);
            let source = glib::timeout_add_local(CAPTION_TICK, move || {
                let Some(this) = weak.upgrade() else {
                    return glib::ControlFlow::Break;
                };
                this.refresh_captions();
                let gone = this
                    .model
                    .borrow()
                    .captions
                    .visible(Instant::now())
                    .is_empty();
                if gone {
                    this.caption_ticker.borrow_mut().take();
                    return glib::ControlFlow::Break;
                }
                glib::ControlFlow::Continue
            });
            *self.caption_ticker.borrow_mut() = Some(source);
        }
    }

    fn set_transcript_state(&self, open: bool) {
        if let Some(action) = self.action("transcript") {
            action.set_state(&open.to_variant());
        }
    }

    fn showing_transcript(&self) -> bool {
        self.chat_split.shows_sidebar()
            && self.panel_stack.visible_child_name().as_deref() == Some("transcript")
    }

    /// Show Transcript: the panel takes the chat's place, and turns the captions on, which the
    /// transcript is made of (as Rusty Teams).
    fn toggle_transcript(&self) {
        if self.showing_transcript() {
            self.chat_split.set_show_sidebar(false);
            return;
        }
        let (allowed, on) = {
            let model = self.model.borrow();
            (model.can_caption(), model.captions.on())
        };
        if !allowed {
            return;
        }
        self.transcript_built.set(true);
        self.sync_transcript(None);
        self.panel_stack.set_visible_child_name("transcript");
        self.chat_split.set_show_sidebar(true);
        self.chat_button.set_active(false);
        self.set_transcript_state(true);
        if !on {
            self.send(CallCommand::SetCaptions(true));
        }
    }

    /// The search filters the entries; the list follows new ones while scrolled to its end,
    /// else Jump to Latest brings it there.
    fn connect_transcript(self: &Rc<Self>, scroller: &gtk::ScrolledWindow) {
        let weak = Rc::downgrade(self);
        self.transcript_list.set_filter_func(move |row| {
            let Some(this) = weak.upgrade() else {
                return true;
            };
            let query = this.transcript_search.text();
            let model = this.model.borrow();
            usize::try_from(row.index())
                .ok()
                .and_then(|index| model.captions.transcript().get(index))
                .is_none_or(|entry| captions::matches(entry, &query))
        });
        let weak = Rc::downgrade(self);
        self.transcript_search.connect_search_changed(move |_| {
            if let Some(this) = weak.upgrade() {
                this.transcript_list.invalidate_filter();
                this.refresh_transcript_placeholder();
            }
        });
        let adjustment = scroller.vadjustment();
        let weak = Rc::downgrade(self);
        adjustment.connect_value_changed(move |adjustment| {
            if let Some(this) = weak.upgrade() {
                let end = adjustment.upper() - adjustment.page_size();
                let follow = adjustment.value() >= end - TRANSCRIPT_BOTTOM_SLACK;
                this.transcript_follow.set(follow);
                this.transcript_latest.set_visible(!follow);
            }
        });
        let weak = Rc::downgrade(self);
        adjustment.connect_changed(move |adjustment| {
            if weak
                .upgrade()
                .is_some_and(|this| this.transcript_follow.get())
            {
                adjustment.set_value(adjustment.upper() - adjustment.page_size());
            }
        });
        let weak = Rc::downgrade(self);
        self.transcript_latest.connect_clicked(move |_| {
            if let Some(this) = weak.upgrade() {
                this.transcript_follow.set(true);
                adjustment.set_value(adjustment.upper() - adjustment.page_size());
            }
        });
    }

    /// Adds the transcript's new entries as rows and updates the one at `changed`; nothing
    /// until the transcript was first shown.
    fn sync_transcript(&self, changed: Option<usize>) {
        if !self.transcript_built.get() {
            return;
        }
        let model = self.model.borrow();
        let entries = model.captions.transcript();
        let mut rows = self.transcript_rows.borrow_mut();
        if let Some(place) = changed
            && let (Some((row, speaker, text)), Some(entry)) = (rows.get(place), entries.get(place))
        {
            speaker.set_label(&entry.speaker);
            text.set_label(&entry.text);
            row.changed();
        }
        for entry in entries.iter().skip(rows.len()) {
            let speaker = gtk::Label::builder()
                .label(&entry.speaker)
                .xalign(0.0)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .css_classes(["heading"])
                .build();
            let time = gtk::Label::builder()
                .label(captions::clock_label(entry.offset))
                .css_classes(["caption", "dimmed", "numeric"])
                .build();
            let head = gtk::Box::builder().spacing(6).build();
            head.append(&speaker);
            head.append(&time);
            let text = gtk::Label::builder()
                .label(&entry.text)
                .wrap(true)
                .wrap_mode(gtk::pango::WrapMode::WordChar)
                .xalign(0.0)
                .selectable(true)
                .build();
            let column = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(2)
                .margin_top(6)
                .margin_bottom(6)
                .margin_start(12)
                .margin_end(12)
                .build();
            column.append(&head);
            column.append(&text);
            let row = gtk::ListBoxRow::builder()
                .activatable(false)
                .focusable(false)
                .child(&column)
                .build();
            self.transcript_list.append(&row);
            rows.push((row, speaker, text));
        }
        drop(rows);
        drop(model);
        self.refresh_transcript_placeholder();
    }

    fn refresh_transcript_placeholder(&self) {
        let empty = self.model.borrow().captions.transcript().is_empty();
        self.transcript_placeholder.set_label(&if empty {
            captions::transcript_empty()
        } else {
            captions::no_match()
        });
    }

    fn refresh_recording(&self) {
        let label = self.model.borrow().recording_label();
        self.recording.set_visible(label.is_some());
        if let Some((text, transcribing)) = label {
            self.recording_label.set_label(&text);
            if transcribing {
                self.recording.add_css_class("transcribing");
            } else {
                self.recording.remove_css_class("transcribing");
            }
        }
    }

    /// The tenant asks you to accept the recording notice: microphone and camera stay off
    /// until you do, as in Rusty Teams. Asked again when you try to unmute.
    fn refresh_consent(self: &Rc<Self>) {
        if !self.model.borrow().consent_required {
            let dialog = self.consent.borrow_mut().take();
            if let Some(dialog) = dialog {
                dialog.force_close();
            }
            return;
        }
        if self.consent.borrow().is_some() {
            return;
        }
        let dialog = adw::AlertDialog::new(
            Some(&gettext("This Meeting Is Being Recorded")),
            Some(&gettext(
                "Your microphone and camera stay off until you accept.",
            )),
        );
        dialog.add_response("accept", &gettext("Accept"));
        dialog.set_response_appearance("accept", adw::ResponseAppearance::Suggested);
        // Accept takes a click, as Rusty Teams' notice: no default response, and no focus on
        // it when the dialog opens, so a Space or Enter meant for something else (typing in
        // the chat panel, push to talk) does not accept. Libadwaita focuses the last enabled
        // response once the dialog is up, so Accept is enabled only after a few frames.
        dialog.set_response_enabled("accept", false);
        let shown = Cell::new((0, 0));
        dialog.add_tick_callback(move |dialog, clock| {
            let (frames, since) = shown.get();
            let since = if frames == 0 {
                clock.frame_time()
            } else {
                since
            };
            shown.set((frames + 1, since));
            if frames < CONSENT_FRAMES || clock.frame_time() - since < CONSENT_DELAY_US {
                return glib::ControlFlow::Continue;
            }
            dialog.set_response_enabled("accept", true);
            glib::ControlFlow::Break
        });
        let weak = Rc::downgrade(self);
        dialog.connect_response(None, move |_, response| {
            let Some(this) = weak.upgrade() else {
                return;
            };
            this.consent.borrow_mut().take();
            if response == "accept" && this.model.borrow().consent_required {
                this.send(CallCommand::ConsentToRecording);
            }
        });
        dialog.present(Some(&self.window));
        *self.consent.borrow_mut() = Some(dialog);
    }

    fn refresh_consult(&self) {
        let consult = self.consult.borrow();
        let held = self.held.borrow();
        let other = held.as_ref().filter(|_| consult.is_none());
        self.held_resume.set_visible(other.is_some());
        self.held_leave.set_visible(other.is_some());
        for (name, enabled) in [
            ("resume-held", other.is_some_and(|held| held.can_resume)),
            ("leave-held", other.is_some_and(|held| held.can_leave)),
            ("merge", held.as_ref().is_some_and(|held| held.can_merge)),
        ] {
            if let Some(action) = self.action(name) {
                action.set_enabled(enabled);
            }
        }
        self.consult_bar
            .set_visible(consult.is_some() || other.is_some());
        let Some(consult) = consult.as_ref() else {
            self.consult_resume.set_visible(false);
            self.consult_transfer.set_visible(false);
            if let Some(held) = other {
                self.consult_label
                    .set_label(&tr!("{name} is on hold", name = held.name));
            }
            return;
        };
        self.consult_label.set_label(&consult.banner_text());
        self.consult_resume
            .set_label(&tr!("Resume {name}", name = consult.held_name));
        let idle = consult.transfer == ConsultTransfer::Idle;
        self.consult_resume.set_visible(idle);
        // Teams is taking the person on hold into this call.
        let merging = held.as_ref().is_some_and(|held| held.merging);
        if let Some(action) = self.action("consult-resume") {
            action.set_enabled(!merging);
        }
        if let Some(action) = self.action("consult-transfer") {
            action.set_enabled(!merging && consult.ready_to_transfer(&self.model.borrow()));
        }
        self.consult_transfer.set_visible(idle);
    }

    fn refresh_share(&self) {
        let model = self.model.borrow();
        let sharing = model.local_share.clone();
        self.share.set_visible(sharing.is_none());
        // Sharing starts once the call is connected and not on hold.
        self.share.set_sensitive(model.media_ready());
        self.stop_share.set_visible(sharing.is_some());
        match &sharing {
            Some(source) => {
                self.share_banner.set_title(&tr!(
                    "You are sharing: {source}",
                    source = crate::calls::share_label(source),
                ));
                self.share_banner.set_revealed(true);
            }
            None => self.share_banner.set_revealed(false),
        }
        let content = model.content_on_stage();
        if content {
            let name = model
                .tiles()
                .into_iter()
                .find(|tile| Some(&tile.mri) == model.sharer.as_ref())
                .map(|tile| tile.name)
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| gettext("Someone"));
            self.share_stage
                .show(Some(&tr!("{name} is sharing", name = name)));
        } else {
            self.share_stage.show(None);
        }
        let board = model.whiteboard_label();
        self.whiteboard_page.set_visible(board.is_some());
        if let Some(label) = &board {
            self.whiteboard_label.set_label(label);
        }
        self.whiteboard_open
            .set_visible(model.whiteboard_url().is_some());
        drop(model);
        self.refresh_more();
        self.refresh_pop_out();
        let content = content || board.is_some();
        self.scroller.set_vexpand(!content);
        self.scroller.set_propagate_natural_height(content);
    }

    /// Pop Out shows while someone else's screen is on this window's stage.
    fn refresh_pop_out(&self) {
        let shown = self.model.borrow().content_on_stage() && !self.share_stage.popped();
        self.pop_out.set_visible(shown);
    }

    /// Alt+Shift+= / - / 0 from any window: zooms the shared screen, where it is.
    pub fn zoom_share(&self, step: ZoomStep) {
        if self.model.borrow().content_on_stage() {
            self.share_stage.zoom(step);
        }
    }

    fn refresh_mute(&self) {
        let model = self.model.borrow();
        // Not muted, but nobody hears you yet: dimmed, saying why, still a mute button.
        let unheard = model.unheard();
        let (icon, tooltip) = if let Some(hint) = unheard.clone() {
            ("microphone-sensitivity-high-symbolic", hint)
        } else if model.mic_on() {
            (
                "microphone-sensitivity-high-symbolic",
                gettext("Mute (Ctrl+Shift+M)"),
            )
        } else if model.listen_only {
            ("microphone-disabled-symbolic", model::no_microphone())
        } else {
            (
                "microphone-disabled-symbolic",
                gettext("Unmute (Ctrl+Shift+M)"),
            )
        };
        self.mic.set_icon_name(icon);
        self.mic.set_tooltip_text(Some(&tooltip));
        // The split button's own name is its arrow's ("Microphone") otherwise.
        self.mic
            .upcast_ref::<gtk::Widget>()
            .update_property(&[gtk::accessible::Property::Label(&tooltip)]);
        if model.mic_on() {
            self.mic.remove_css_class("muted");
        } else {
            self.mic.add_css_class("muted");
        }
        if unheard.is_some() {
            self.mic.add_css_class("dimmed");
        } else {
            self.mic.remove_css_class("dimmed");
        }
        if let Some(action) = self.action("mute") {
            action.set_enabled(model.can_unmute());
        }
        drop(model);
        self.meter.set(0.);
        self.refresh_push_to_talk();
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
        if let Some(action) = self.action("camera") {
            action.set_state(&choice_key(&model.camera).to_variant());
        }
        if let Some(action) = self.action("input") {
            action.set_state(&choice_key(&model.input).to_variant());
        }
        if let Some(action) = self.action("output") {
            action.set_state(&choice_key(&model.output).to_variant());
        }

        let devices = gio::Menu::new();
        if model.listen_only {
            let item = gio::MenuItem::new(Some(&model::no_microphone()), Some("call.none"));
            devices.append_item(&item);
        } else {
            for entry in model.input_entries() {
                let item =
                    gio::MenuItem::new(Some(&crate::calls::device_label(&entry.label)), None);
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
        processing.append(
            Some(gettext("Noise Suppression").as_str()),
            Some("call.noise-suppression"),
        );
        processing.append(
            Some(&gettext("Automatically Adjust Mic Sensitivity")),
            Some("call.auto-gain"),
        );
        processing.append(
            Some(gettext("Music Mode").as_str()),
            Some("call.music-mode"),
        );
        let mic_menu = gio::Menu::new();
        mic_menu.append_section(Some(&gettext("Microphone")), &devices);
        mic_menu.append_section(None, &level);
        mic_menu.append_section(None, &processing);

        let outputs = gio::Menu::new();
        for entry in model.output_entries() {
            let item = gio::MenuItem::new(Some(&crate::calls::device_label(&entry.label)), None);
            item.set_action_and_target_value(
                Some("call.output"),
                Some(&choice_key(&entry.choice).to_variant()),
            );
            outputs.append_item(&item);
        }
        let speaker_menu = gio::Menu::new();
        speaker_menu.append_section(Some(&gettext("Speaker")), &outputs);

        let cameras = gio::Menu::new();
        if model.cameras.is_empty() {
            cameras.append(Some(&model::no_camera()), Some("call.none"));
        } else {
            for entry in model.camera_entries() {
                let item =
                    gio::MenuItem::new(Some(&crate::calls::device_label(&entry.label)), None);
                item.set_action_and_target_value(
                    Some("call.camera"),
                    Some(&choice_key(&entry.choice).to_variant()),
                );
                cameras.append_item(&item);
            }
        }
        let camera_menu = gio::Menu::new();
        camera_menu.append_section(Some(&gettext("Camera")), &cameras);
        // Rusty Teams' camera menu: Effects, then Background.
        let effects = gio::Menu::new();
        for (label, name) in EFFECT_ITEMS {
            effects.append(Some(&gettext(label)), Some(&format!("call.{name}")));
        }
        camera_menu.append_section(Some(&gettext("Effects")), &effects);
        let background = gio::Menu::new();
        background.append(Some(&effects::none()), Some("call.background::none"));
        background.append(Some(&effects::blur()), Some("call.background::blur"));
        background.append(
            Some(gettext("Choose Background…").as_str()),
            Some("call.choose-background"),
        );
        camera_menu.append_section(Some(&gettext("Background")), &background);

        let share_menu = gio::Menu::new();
        let sources = gio::Menu::new();
        match model.share_picker {
            SharePicker::Portal => {
                sources.append(
                    Some(&gettext("Share Entire Screen")),
                    Some("call.share-portal::screen"),
                );
                sources.append(
                    Some(gettext("Share a Window…").as_str()),
                    Some("call.share-portal::window"),
                );
            }
            SharePicker::List if model.share_sources.is_empty() => {
                sources.append(
                    Some(gettext("No windows found").as_str()),
                    Some("call.none"),
                );
            }
            SharePicker::List => {
                for source in &model.share_sources {
                    let item = gio::MenuItem::new(Some(&crate::calls::share_label(source)), None);
                    item.set_action_and_target_value(
                        Some("call.share-source"),
                        Some(&source.id.to_variant()),
                    );
                    sources.append_item(&item);
                }
            }
        }
        share_menu.append_section(Some(&gettext("Share content")), &sources);
        drop(model);
        self.camera_popover.set_menu_model(Some(&camera_menu));
        self.share_popover.set_menu_model(Some(&share_menu));

        if self.meter.widget.parent().is_some() {
            self.mic_popover.remove_child(&self.meter.widget);
        }
        self.mic_popover.set_menu_model(Some(&mic_menu));
        self.mic_popover.add_child(&self.meter.widget, LEVEL_CHILD);
        self.speaker_popover.set_menu_model(Some(&speaker_menu));
        self.refresh_mic_actions();
    }

    fn finish(self: &Rc<Self>, reason: EndReason) {
        self.model.borrow_mut().follow_closed_room(&reason);
        if let Some(source) = self.ticker.borrow_mut().take() {
            source.remove();
        }
        if let Some(source) = self.caption_ticker.borrow_mut().take() {
            source.remove();
        }
        self.captions_band.set_visible(false);
        let consent = self.consent.borrow_mut().take();
        if let Some(dialog) = consent {
            dialog.force_close();
        }
        // The call is over, so this closes them.
        self.rooms.refresh();
        self.ringback.borrow_mut().take();
        // What was typed in the chat beside the call goes to the main window's chat, not away.
        self.chat_split.set_show_sidebar(false);
        let chat = self.chat.borrow_mut().take();
        if let (Some(chat), Some(calls)) = (chat, self.calls.upgrade())
            && let Some(target) = chat.target()
        {
            calls.keep_voice(&chat.composer.recorder);
            let draft = chat.composer.draft_body();
            let files = chat.composer.attached();
            if !draft.is_empty() || !files.is_empty() {
                calls.keep_unsent(&target.id, &draft, files);
            }
        }
        self.self_view.set_visible(false);
        self.share_banner.set_revealed(false);
        self.share_stage.bring_back();
        let kind = self.model.borrow().info.kind;
        let gives_way = self.held.borrow().is_some();
        if let Some(calls) = self.calls.upgrade() {
            calls.call_ended(self, &reason);
        }
        // A consult call gives way to the held call, a move to the other meeting: no end page.
        let consulting =
            gives_way || self.consult.borrow().is_some() || self.model.borrow().moving.is_some();
        match model::end_screen(&reason, kind) {
            Some((heading, description)) if self.window.is_visible() && !consulting => {
                self.end_page.set_title(&heading);
                self.end_page.set_description(Some(&description));
                let can_retry =
                    kind == CallKind::Test || self.model.borrow().info.conversation_id.is_some();
                // A 1:1 call can have become a group call.
                self.retry.set_label(&model::retry_label(kind));
                self.retry.set_visible(can_retry);
                self.stack.set_visible_child_name("ended");
                self.title.set_subtitle("");
            }
            _ => self.window.close(),
        }
    }
}
