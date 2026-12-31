//! What the call window shows, kept apart from the widgets: the engine's updates go in, texts
//! and participant tiles come out. Texts are the Teams ones the Rusty Teams call view uses.

use std::time::{Duration, Instant};

use calling::video_frame::VideoKey;
use calling::{
    CallState, CallUpdate, CameraDevice, DeviceChoice, DeviceEntry, DeviceLists, EndKind,
    EndReason, HoldState, MeetingCapability, MeetingRole, MicSettings, Progress, Replacement,
    RosterEntry, SharePicker, ShareSource, TileDetail, VideoWant,
};
use teams_core::RecordingPolicy;

use super::captions::Captions;
use super::health::HealthState;
use crate::calls::{CallInfo, CallKind};
use crate::i18n::{gettext, pgettext, tr};

pub fn calling() -> String {
    gettext("Calling…")
}

/// Rusty Teams' `calls.model.joining`.
pub fn joining() -> String {
    gettext("Joining…")
}

pub fn ringing() -> String {
    gettext("Ringing")
}

pub fn connecting() -> String {
    gettext("Connecting…")
}

pub fn reconnecting() -> String {
    gettext("Reconnecting…")
}

pub fn on_hold() -> String {
    gettext("On hold")
}

pub fn you_on_hold() -> String {
    gettext("You're on hold")
}

pub fn lobby() -> String {
    gettext("Waiting in the lobby…")
}

pub fn no_microphone() -> String {
    gettext("No microphone found")
}

pub fn no_camera() -> String {
    gettext("No camera found")
}

/// The English text of an engine notice: `calling::notices` sends catalog keys, with details
/// after `NOTICE_DETAIL_SEP` for `%{detail}` and `%{detail2}`. The texts are Rusty Teams'
/// (`calls.notice.*` in `crates/app-base/locales/en.yml`). A notice that is no key is shown as it
/// is.
pub fn notice_text(notice: &str) -> String {
    let mut parts = notice.split(calling::notices::NOTICE_DETAIL_SEP);
    let key = parts.next().unwrap_or_default();
    let Some(template) = notice_template(key) else {
        if key.starts_with(NOTICE_PREFIX) {
            log::warn!("call notice without a text: {key}");
            return generic_notice();
        }
        return notice.to_owned();
    };
    // A detail can be a key itself (why a share stopped).
    let detail = |text: Option<&str>| {
        let text = text.unwrap_or_default();
        notice_template(text).unwrap_or_else(|| text.to_owned())
    };
    let (first, second) = (detail(parts.next()), detail(parts.next()));
    template
        .replace("%{detail2}", &second)
        .replace("%{detail}", &first)
}

const NOTICE_PREFIX: &str = "calls.notice.";
fn generic_notice() -> String {
    gettext("Something went wrong in the call")
}

fn notice_template(key: &str) -> Option<String> {
    use calling::notices::*;
    Some(match key {
        CONSENT_FIRST_NOTICE => gettext("Accept the recording notice first"),
        ON_HOLD_NOTICE => gettext("Resume the call first"),
        CHANGE_RUNNING_NOTICE => gettext("Another change is still running, try again in a moment"),
        VIDEO_FAILED_NOTICE => gettext("Video could not start, the call stays audio only"),
        SHARE_QUEUED_NOTICE => gettext("Sharing starts in a moment"),
        SHARE_REFUSED_NOTICE => gettext("The other side did not accept the screen share"),
        NOT_CONNECTED_FOR_VIDEO => gettext("Video starts once the call is connected"),
        PORTAL_UNAVAILABLE_NOTICE => {
            gettext("Screen sharing needs a desktop portal on this system")
        }
        SHARE_SOURCE_GONE_NOTICE => gettext("The shared source is no longer available"),
        CALL_TRANSFERRED_NOTICE => gettext("Call transferred"),
        TRANSFER_FAILED_NOTICE => gettext("The transfer did not go through"),
        RECORDING_JOIN_FAILED_NOTICE => gettext("The recording service could not join"),
        ECHO_TEST_FAILED_NOTICE => gettext("The test call could not start"),
        CAPTIONS_JOIN_FAILED_NOTICE => gettext("The captions service could not join"),
        CAPTION_LANGUAGE_FAILED_NOTICE => gettext("Could not change the spoken language"),
        CAMERA_START_NOTICE => gettext("Camera could not start: %{detail}"),
        CAMERA_RESTART_NOTICE => gettext("Camera could not restart: %{detail}"),
        SHARING_START_NOTICE => gettext("Sharing could not start: %{detail}"),
        RAISE_HAND_FAILED_NOTICE => gettext("Could not raise your hand"),
        LOWER_HAND_FAILED_NOTICE => gettext("Could not lower your hand"),
        LOWER_THAT_HAND_FAILED_NOTICE => gettext("Could not lower that hand"),
        LOWER_ALL_HANDS_FAILED_NOTICE => gettext("Could not lower all hands"),
        CONFIRM_RECORDING_FAILED_NOTICE => gettext("Could not confirm the recording notice"),
        HOLD_FAILED_NOTICE => gettext("Could not put the call on hold"),
        RESUME_FAILED_NOTICE => gettext("Could not resume the call"),
        TRANSFER_NOT_ALLOWED_NOTICE => gettext("This call cannot be transferred"),
        TRANSFER_CALL_FAILED_NOTICE => gettext("Could not transfer the call"),
        TRANSFERRING_NOTICE => gettext("Transferring to %{detail}…"),
        WHITEBOARDS_MEETINGS_ONLY_NOTICE => gettext("Whiteboards belong to meetings"),
        WHITEBOARD_OPEN_FAILED_NOTICE => gettext("The whiteboard could not be opened"),
        REACTION_FAILED_NOTICE => gettext("Could not send the reaction"),
        RECORDING_NOT_STARTED_NOTICE => gettext("The recording did not start"),
        RECORDING_START_FAILED_NOTICE => gettext("The recording could not start"),
        CAPTIONS_START_FAILED_NOTICE => gettext("Captions could not start"),
        HOLD_CHANGE_FAILED_NOTICE => gettext("The hold did not go through"),
        RECORDING_STOP_FAILED_NOTICE => gettext("The recording could not be stopped"),
        BACKGROUND_IMAGE_FAILED_NOTICE => gettext("That background image could not be used"),
        CAMERA_EFFECTS_FAILED_NOTICE => gettext(
            "Camera effects couldn’t start. Your video stays hidden while a background is selected.",
        ),
        CAMERA_STOPPED_NOTICE => gettext("Camera stopped: %{detail}"),
        SCREEN_SHARE_STOPPED_NOTICE => gettext("Screen share stopped: %{detail}"),
        SHARE_STOPPED_GROUP_CALL_NOTICE => {
            gettext("Screen sharing stopped when the call became a group call")
        }
        ADMIT_FAILED_NOTICE => gettext("Could not admit that person"),
        ADMIT_ALL_FAILED_NOTICE => gettext("Could not admit everyone"),
        DENY_FAILED_NOTICE => gettext("Could not deny that person"),
        REMOVE_PARTICIPANT_FAILED_NOTICE => gettext("Could not remove that person"),
        MUTE_PARTICIPANT_FAILED_NOTICE => gettext("Could not mute that person"),
        MUTE_ALL_FAILED_NOTICE => gettext("Could not mute everyone"),
        MEETING_LOCK_FAILED_NOTICE => gettext("Could not change the meeting lock"),
        CHANGE_ROLE_FAILED_NOTICE => gettext("Could not change that role"),
        MIC_SETTING_FAILED_NOTICE => gettext("Could not change that microphone setting"),
        CAMERA_SETTING_FAILED_NOTICE => gettext("Could not change that camera setting"),
        ATTENDEE_SETTINGS_FAILED_NOTICE => gettext("Could not change the attendee settings"),
        INVITE_PERSON_FAILED_NOTICE => gettext("Could not invite that person"),
        SPOTLIGHT_FAILED_NOTICE => gettext("Could not spotlight that person"),
        STOP_SPOTLIGHT_FAILED_NOTICE => gettext("Could not stop the spotlight"),
        CAPTIONS_NO_CHAT_NOTICE => {
            gettext("This call has no chat for the captions and the recording")
        }
        MIC_DEFAULT_FALLBACK_NOTICE => gettext(
            "The picked microphone could not be captured while sharing sound, using the default one",
        ),
        MIC_UNAVAILABLE_SHARING_NOTICE => gettext(
            "The microphone could not be captured while sharing sound, others cannot hear you",
        ),
        COMPUTER_SOUND_FAILED_NOTICE => {
            gettext("Computer sound could not start, sharing without it")
        }
        MIC_PROCESSING_FAILED_NOTICE => {
            gettext("Microphone processing could not start, using the standard microphone")
        }
        MIC_STARTING_NOTICE => {
            gettext("Your microphone is still starting, others cannot hear you yet")
        }
        MIC_START_FAILED_NOTICE => gettext(
            "Your microphone could not start, others cannot hear you. Mute and unmute to try again, or pick another microphone.",
        ),
        DEVICE_DISCONNECTED_NOTICE => gettext("%{detail} disconnected."),
        DEVICE_DISCONNECTED_USING_NOTICE => gettext("%{detail} disconnected. Using %{detail2}."),
        STOP_REASON_MACOS => gettext("macOS stopped the capture"),
        STOP_REASON_SYSTEM => gettext("the system stopped the capture"),
        STOP_REASON_NO_PICTURE => gettext("the system delivered no picture"),
        MUTED_BY_SOMEONE_NOTICE => gettext("You've been muted. Someone in the meeting muted you."),
        SPEAKING_WHILE_MUTED_NOTICE => gettext("Your microphone is muted."),
        MEETING_TIMER_FAILED_NOTICE => gettext("Could not update the meeting timer"),
        _ => return None,
    })
}

/// Up to this many people get the large video, as in Rusty Teams' gallery.
const LARGE_GALLERY_TILES: usize = 4;
/// Lit segments of the microphone level row, as in Teams.
pub const SEGMENTS: u8 = 17;
const FLOOR_DB: f32 = -60.;

/// Which parts of the window an update touched.
#[derive(Debug, Clone, PartialEq)]
pub enum Changed {
    Nothing,
    Status,
    People,
    Muted,
    Devices,
    Level,
    Camera,
    /// New video pictures wait in the call's video hub.
    Video,
    VideoStopped(VideoKey),
    /// Someone's screen share, or yours, started or stopped; or the share menu changed.
    Share,
    Transfer {
        succeeded: bool,
    },
    /// This is a breakout room, with the way back known.
    Room,
    /// The organizer opened your breakout room, or closed it.
    Breakout(calling::BreakoutMove),
    /// The link a consulted transfer replaces.
    Replacement(Replacement),
    /// On hold and silent, so another call may begin.
    HeldForSwitch,
    /// The person on hold came into this call, or could not.
    Merged {
        succeeded: bool,
    },
    Notice(String),
    /// Your hand went up or down.
    Hand,
    /// The meeting's countdown timer was started, changed or taken away.
    Timer,
    /// The meeting's chat became known.
    Chat,
    /// Someone reacted: shown floating over the stage for a moment.
    Reaction {
        name: String,
        emoji: String,
    },
    /// The live captions went on, off, or could not start.
    Captions,
    /// A caption came: the band changed, and the transcript entry at this place.
    Caption(usize),
    /// The meeting's recording or transcription started or stopped, or who may start it changed.
    Recording,
    /// Whether you must accept the recording notice first changed.
    Consent,
    /// A new network measurement came, or incoming video went on or off.
    Health,
    /// The whiteboard Teams opened for you (More › Whiteboard), to open in the browser.
    WhiteboardUrl(String),
    Ended(EndReason),
}

/// Recorders, caption bots and the like.
const BOT_PREFIX: &str = "28:";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tile {
    pub mri: String,
    pub name: String,
    pub user_id: Option<String>,
    pub muted: bool,
    pub speaking: bool,
    /// The camera is on: the tile shows video once pictures arrive.
    pub video: bool,
    pub sharing: bool,
    /// Under the name while the call is not connected yet.
    pub caption: Option<String>,
    /// Their hand is up: its place in the queue of raised hands, from 1.
    pub hand: Option<usize>,
    /// You may mute them: they are in the call with the microphone on.
    pub can_mute: bool,
    /// You may remove them from the meeting.
    pub can_remove: bool,
}

#[derive(Debug, Clone)]
pub struct CallModel {
    pub info: CallInfo,
    /// In a breakout room: its main meeting.
    pub main_meeting: Option<CallInfo>,
    /// Leaving for a breakout room, or back to the main meeting.
    pub moving: Option<crate::calls::Moving>,
    /// You left yourself: nothing is joined after this call.
    pub leaving: bool,
    pub state: CallState,
    pub progress: Option<Progress>,
    pub muted: bool,
    pub listen_only: bool,
    /// Whether the others hear your microphone when you are not muted: Teams connects the call
    /// before the microphone records (Rusty Teams' `mic_status`).
    pub mic_status: calling::MicStatus,
    pub devices: DeviceLists,
    pub input: DeviceChoice,
    pub output: DeviceChoice,
    pub mic: MicSettings,
    pub camera_on: bool,
    pub cameras: Vec<CameraDevice>,
    pub camera: DeviceChoice,
    /// Who shares a screen with the call.
    pub sharer: Option<String>,
    /// What you share.
    pub local_share: Option<ShareSource>,
    pub share_picker: SharePicker,
    pub share_sources: Vec<ShareSource>,
    own_mri: Option<String>,
    roster: Vec<RosterEntry>,
    /// Your meeting role and organizer flag, as the roster last listed you: kept while your
    /// entry is briefly missing, as in Rusty Teams.
    own_role: (Option<MeetingRole>, bool),
    /// You organize the meeting, from what you joined (your id is its organizer's): Rusty
    /// Teams' `can_end_meeting`, also before the roster says so.
    pub join_organizer: bool,
    /// Your hand is up.
    pub own_hand: bool,
    /// The meeting's chat, as Teams names it once you joined.
    meeting_chat: Option<String>,
    /// Your reactions as you sent them: Teams' echo of one is not shown again.
    own_reactions: Vec<(calling::Reaction, std::time::Instant)>,
    speakers: Vec<String>,
    pub local_level: f32,
    pub hold: HoldState,
    /// The link that takes the other person of this call into another one.
    pub replacement: Option<Replacement>,
    /// The chat Teams names for a 1:1 call: everybody's, once more people came in.
    joined_chat: Option<String>,
    /// A 1:1 call that became a group call.
    grown: bool,
    /// Waiting in a meeting's lobby until someone lets you in.
    pub lobby: bool,
    pub captions: Captions,
    /// The meeting is recorded (only its sound when `recording_audio_only`) or transcribed: the
    /// meeting's state, as everyone in it sees it.
    pub recording: bool,
    pub recording_audio_only: bool,
    pub transcribing: bool,
    /// The tenant wants you to accept the recording notice; microphone and camera stay off
    /// until you do.
    pub consent_required: bool,
    /// What decides who may start a recording or transcription (`super::recording`): the
    /// meeting's own switches, a start on its way, the meeting's org and yours, and your org's
    /// policy (everything allowed until it is known, as in Rusty Teams).
    pub capability: MeetingCapability,
    pub record_pending: bool,
    pub meeting_tenant: Option<String>,
    pub own_tenant: Option<String>,
    pub recording_policy: RecordingPolicy,
    /// The engine's last network measurement and the unstable network banner.
    pub health: HealthState,
    /// A whiteboard someone shares with the meeting.
    pub whiteboard: Option<calling::ContentShare>,
    /// The meeting's countdown while it runs or is paused.
    pub timer: Option<calling::MeetingTimerState>,
}

impl CallModel {
    pub fn new(
        info: CallInfo,
        input: DeviceChoice,
        output: DeviceChoice,
        mic: MicSettings,
        camera: DeviceChoice,
    ) -> Self {
        CallModel {
            camera_on: info.video,
            info,
            state: CallState::Connecting,
            progress: None,
            muted: false,
            listen_only: false,
            mic_status: calling::MicStatus::Ready,
            devices: DeviceLists::default(),
            input,
            output,
            mic,
            cameras: Vec::new(),
            camera,
            sharer: None,
            local_share: None,
            share_picker: calling::screen::current_share_picker(),
            share_sources: Vec::new(),
            own_mri: None,
            roster: Vec::new(),
            own_role: (None, false),
            join_organizer: false,
            main_meeting: None,
            moving: None,
            leaving: false,
            own_hand: false,
            meeting_chat: None,
            own_reactions: Vec::new(),
            speakers: Vec::new(),
            local_level: 0.,
            hold: HoldState::Active,
            replacement: None,
            joined_chat: None,
            grown: false,
            lobby: false,
            captions: Captions::default(),
            recording: false,
            recording_audio_only: false,
            transcribing: false,
            consent_required: false,
            capability: MeetingCapability::default(),
            record_pending: false,
            meeting_tenant: None,
            own_tenant: None,
            recording_policy: RecordingPolicy::default(),
            health: HealthState::default(),
            whiteboard: None,
            timer: None,
        }
    }

    pub fn apply(&mut self, update: CallUpdate) -> Changed {
        match update {
            CallUpdate::State(CallState::Ended { reason }) => {
                self.state = CallState::Ended {
                    reason: reason.clone(),
                };
                Changed::Ended(reason)
            }
            CallUpdate::State(state) => {
                self.state = state;
                Changed::Status
            }
            CallUpdate::Progress(progress) => {
                self.progress = Some(progress);
                Changed::Status
            }
            CallUpdate::Hold(hold) => {
                self.hold = hold;
                Changed::Status
            }
            CallUpdate::Lobby(lobby) => {
                self.lobby = lobby;
                Changed::Status
            }
            CallUpdate::Muted(muted) => {
                self.muted = muted;
                if muted {
                    self.local_level = 0.;
                }
                Changed::Muted
            }
            CallUpdate::ListenOnly(listen_only) => {
                self.listen_only = listen_only;
                Changed::Muted
            }
            CallUpdate::Microphone(status) => {
                self.mic_status = status;
                Changed::Muted
            }
            CallUpdate::Devices(devices) => {
                self.devices = devices;
                Changed::Devices
            }
            CallUpdate::Selected { input, output } => {
                self.input = input;
                self.output = output;
                Changed::Devices
            }
            CallUpdate::Levels { local, .. } => {
                self.local_level = if self.muted { 0. } else { local };
                Changed::Level
            }
            CallUpdate::OwnIdentity { mri } => {
                if let Some(entry) = self.roster.iter().find(|entry| entry.mri == mri) {
                    self.own_role = (entry.role, entry.organizer);
                }
                self.own_mri = Some(mri);
                Changed::People
            }
            CallUpdate::Roster(roster) => {
                // Someone else may lower your hand: the roster says so, not only your own click.
                let own = self.own_mri.as_deref();
                if let Some(entry) = roster.iter().find(|entry| Some(entry.mri.as_str()) == own) {
                    self.own_hand = entry.hand.is_some();
                    self.own_role = (entry.role, entry.organizer);
                }
                self.roster = roster;
                self.follow_growth();
                Changed::People
            }
            CallUpdate::Speakers(speakers) => {
                if speakers == self.speakers {
                    return Changed::Nothing;
                }
                self.speakers = speakers;
                Changed::People
            }
            CallUpdate::Camera(on) => {
                self.camera_on = on;
                Changed::Camera
            }
            CallUpdate::Cameras(cameras) => {
                self.cameras = cameras;
                Changed::Camera
            }
            CallUpdate::VideoReady => Changed::Video,
            CallUpdate::VideoStopped(key) => Changed::VideoStopped(key),
            CallUpdate::ScreenShare(sharer) => {
                self.sharer = sharer;
                Changed::Share
            }
            CallUpdate::LocalShare(source) => {
                self.local_share = source;
                Changed::Share
            }
            CallUpdate::SharePicker(picker) => {
                self.share_picker = picker;
                Changed::Share
            }
            CallUpdate::ShareSources(sources) => {
                self.share_sources = sources;
                Changed::Share
            }
            CallUpdate::TransferResult { succeeded } => Changed::Transfer { succeeded },
            CallUpdate::ReplacementLink(replacement) => {
                self.replacement = Some(replacement.clone());
                Changed::Replacement(replacement)
            }
            CallUpdate::HeldForSwitch => Changed::HeldForSwitch,
            CallUpdate::MergeResult { succeeded } => Changed::Merged { succeeded },
            CallUpdate::BreakoutMove(moved) => Changed::Breakout(moved),
            // Nothing to tell someone who may not unmute.
            CallUpdate::Notice(text)
                if text == calling::notices::SPEAKING_WHILE_MUTED_NOTICE && !self.can_unmute() =>
            {
                Changed::Nothing
            }
            CallUpdate::Notice(text) => Changed::Notice(text),
            CallUpdate::SpokenLanguage(tag) => {
                self.captions.meeting_language(&tag);
                Changed::Nothing
            }
            CallUpdate::OwnHand(hand) => {
                self.own_hand = hand.is_some();
                Changed::Hand
            }
            CallUpdate::Reaction { mri, reaction } => {
                let now = std::time::Instant::now();
                self.own_reactions
                    .retain(|(_, at)| now.saturating_duration_since(*at) < OWN_ECHO_WINDOW);
                let own = self.own_mri.as_deref() == Some(mri.as_str());
                let echo = own
                    .then(|| {
                        self.own_reactions
                            .iter()
                            .position(|(sent, _)| *sent == reaction)
                    })
                    .flatten();
                match echo {
                    Some(index) => {
                        self.own_reactions.remove(index);
                        Changed::Nothing
                    }
                    None => Changed::Reaction {
                        name: self.name_of(&mri),
                        emoji: reaction_emoji(&reaction),
                    },
                }
            }
            // Only a meeting has a chat of its own (as Rusty Teams).
            CallUpdate::MeetingChat(thread) if self.info.kind == CallKind::Direct => {
                self.joined_chat = Some(thread);
                Changed::Nothing
            }
            CallUpdate::MeetingChat(thread) if self.grown => {
                self.info.conversation_id = Some(thread);
                Changed::Chat
            }
            CallUpdate::MeetingChat(thread) if self.info.kind == CallKind::Meeting => {
                self.meeting_chat = Some(thread);
                Changed::Chat
            }
            CallUpdate::Captions(state) => {
                self.captions.set_state(state);
                Changed::Captions
            }
            CallUpdate::Caption(entry) => {
                let since = self.connected_since();
                match self.captions.note(entry, Instant::now(), since) {
                    Some(place) => Changed::Caption(place),
                    None => Changed::Nothing,
                }
            }
            CallUpdate::Recording(on) => {
                self.recording = on;
                Changed::Recording
            }
            CallUpdate::RecordingAudioOnly(audio_only) => {
                self.recording_audio_only = audio_only;
                Changed::Recording
            }
            CallUpdate::Transcribing(on) => {
                self.transcribing = on;
                Changed::Recording
            }
            CallUpdate::ConsentRequired(required) => {
                self.consent_required = required;
                Changed::Consent
            }
            CallUpdate::RecordingPending(pending) => {
                self.record_pending = pending;
                Changed::Recording
            }
            CallUpdate::Capability(capability) => {
                self.capability = capability;
                Changed::Recording
            }
            CallUpdate::MeetingTenant(tenant) => {
                self.meeting_tenant = Some(tenant);
                Changed::Recording
            }
            CallUpdate::Health(health) => {
                self.health.apply(health);
                Changed::Health
            }
            CallUpdate::IncomingVideo(enabled) => {
                self.health.incoming_video = enabled;
                Changed::Health
            }
            CallUpdate::Whiteboard(share) => {
                self.whiteboard = share;
                Changed::Share
            }
            CallUpdate::WhiteboardUrl(url) => Changed::WhiteboardUrl(url),
            // A room joined directly, not by a move from its main meeting.
            CallUpdate::BreakoutRoom { main } => {
                if self.main_meeting.is_none() {
                    self.main_meeting = Some(CallInfo::of_meeting(main));
                }
                Changed::Room
            }
            CallUpdate::MeetingTimer(timer) => {
                self.timer = timer.is_active().then_some(timer);
                Changed::Timer
            }
            _ => Changed::Nothing,
        }
    }

    /// The room closed under you: back to the main meeting, as Rusty Teams' `room_closed_move`.
    pub fn follow_closed_room(&mut self, reason: &EndReason) {
        if self.leaving
            || self.moving.is_some()
            || *reason != EndReason::Remote(calling::EndKind::RoomClosed)
        {
            return;
        }
        self.moving = self.main_meeting.as_ref().and_then(|main| {
            Some(crate::calls::Moving {
                info: CallInfo {
                    video: false,
                    people: Vec::new(),
                    meeting: Some(main.meeting.clone()?),
                    ..main.clone()
                },
                main: None,
            })
        });
    }

    pub fn connected_since(&self) -> Option<Instant> {
        match self.state {
            CallState::Connected { since } | CallState::Reconnecting { since } => Some(since),
            _ => None,
        }
    }

    pub fn ended(&self) -> bool {
        matches!(self.state, CallState::Ended { .. })
    }

    /// The far end rings: play the ringback tone.
    pub fn ringing_out(&self) -> bool {
        !self.info.incoming
            && self.progress == Some(Progress::Ringing)
            && matches!(self.state, CallState::Idle | CallState::Connecting)
    }

    pub fn can_unmute(&self) -> bool {
        !self.listen_only
    }

    /// You are not muted, but the others cannot hear you: the microphone still starts or did
    /// not start. What the mute button says then, as Rusty Teams' `mic_action`.
    pub fn unheard(&self) -> Option<String> {
        use calling::MicStatus;
        use calling::notices::*;
        let key = match self.mic_status {
            _ if self.muted || self.hold != HoldState::Active || !self.can_unmute() => {
                return None;
            }
            MicStatus::Ready => return None,
            MicStatus::Starting => MIC_STARTING_NOTICE,
            MicStatus::Failed => MIC_START_FAILED_NOTICE,
            MicStatus::FailedWhileSharing => MIC_UNAVAILABLE_SHARING_NOTICE,
        };
        notice_template(key)
    }

    fn connecting_text(&self) -> String {
        match (self.info.kind, self.progress) {
            _ if self.info.incoming => connecting(),
            // Nobody is called: a meeting is joined, and so is a group chat's room.
            (CallKind::Meeting, _) => joining(),
            _ if self.info.is_group_room() => joining(),
            (CallKind::Test, _) => calling(),
            (_, Some(Progress::Ringing)) => ringing(),
            _ => calling(),
        }
    }

    /// The title bar's second line: progress, the call's length or the hold state.
    pub fn status(&self, now: Instant) -> String {
        match self.hold {
            HoldState::Local => return on_hold(),
            HoldState::Remote => return you_on_hold(),
            HoldState::Active => {}
        }
        if self.lobby {
            return lobby();
        }
        match &self.state {
            CallState::Idle | CallState::Connecting => self.connecting_text(),
            CallState::Connected { since } => duration_text(now.saturating_duration_since(*since)),
            CallState::Reconnecting { .. } => reconnecting(),
            CallState::Ended { .. } => String::new(),
        }
    }

    /// The chat the call's Chat panel shows: the meeting's, or the chat the call started from.
    pub fn chat_id(&self) -> Option<String> {
        self.meeting_chat
            .clone()
            .or_else(|| self.info.conversation_id.clone())
    }

    /// Your reaction shows at once, as in Rusty Teams; its echo from Teams is then skipped.
    pub fn sent_reaction(&mut self, reaction: calling::Reaction) -> Changed {
        let emoji = reaction_emoji(&reaction);
        self.own_reactions
            .push((reaction, std::time::Instant::now()));
        Changed::Reaction {
            name: gettext("You"),
            emoji,
        }
    }

    /// "You", or their name from the roster or the call's people.
    pub fn name_of(&self, mri: &str) -> String {
        if self.own_mri.as_deref() == Some(mri) {
            return gettext("You");
        }
        self.roster
            .iter()
            .find(|entry| entry.mri == mri)
            .map(|entry| entry.display_name.clone())
            .filter(|name| !name.trim().is_empty())
            .or_else(|| {
                self.info
                    .people
                    .iter()
                    .find(|person| person.mri == mri)
                    .map(|person| person.name.clone())
            })
            .unwrap_or_else(|| gettext("Someone"))
    }

    /// The people in the call without me: the roster once there is one, the people called
    /// until then.
    pub fn tiles(&self) -> Vec<Tile> {
        let own = self.own_mri.as_deref();
        let roster_hands = &raised_hands(&self.roster);
        let manage = self.can_manage();
        let others: Vec<&RosterEntry> = self
            .roster
            .iter()
            .filter(|entry| Some(entry.mri.as_str()) != own && !entry.in_lobby)
            .collect();
        if !others.is_empty() {
            return others
                .into_iter()
                .map(|entry| {
                    let known = self
                        .info
                        .people
                        .iter()
                        .find(|person| person.mri == entry.mri);
                    let name = if entry.display_name.trim().is_empty() {
                        known.map(|person| person.name.clone()).unwrap_or_default()
                    } else {
                        entry.display_name.clone()
                    };
                    Tile {
                        user_id: crate::calls::Person {
                            mri: entry.mri.clone(),
                            name: name.clone(),
                        }
                        .user_id()
                        .map(str::to_owned),
                        mri: entry.mri.clone(),
                        name,
                        muted: entry.muted,
                        speaking: self.speakers.contains(&entry.mri),
                        video: entry.has_video,
                        sharing: entry.sharing,
                        hand: hand_place(roster_hands, &entry.mri),
                        caption: None,
                        can_mute: manage && !entry.muted,
                        can_remove: manage,
                    }
                })
                .collect();
        }
        let caption = (self.connected_since().is_none()).then(|| self.connecting_text());
        self.info
            .people
            .iter()
            .map(|person| Tile {
                mri: person.mri.clone(),
                name: person.name.clone(),
                user_id: person.user_id().map(str::to_owned),
                muted: false,
                speaking: self.speakers.contains(&person.mri),
                video: false,
                sharing: false,
                caption: caption.clone(),
                hand: None,
                can_mute: false,
                can_remove: false,
            })
            .collect()
    }

    pub fn input_entries(&self) -> Vec<DeviceEntry> {
        self.devices.input_entries()
    }

    pub fn output_entries(&self) -> Vec<DeviceEntry> {
        self.devices.output_entries()
    }

    pub fn camera_entries(&self) -> Vec<DeviceEntry> {
        calling::camera::camera_entries(&self.cameras)
    }

    /// A 1:1 call with a second other person is a group call from then on, as in Rusty Teams,
    /// with everybody's chat and names.
    fn follow_growth(&mut self) {
        if self.info.kind != CallKind::Direct && !self.grown {
            return;
        }
        // Not the bot that records or captions the call, nor who is still being called.
        let names: Vec<String> = self
            .tiles()
            .into_iter()
            .filter(|tile| tile.caption.is_none() && !tile.mri.starts_with(BOT_PREFIX))
            .map(|tile| tile.name)
            .collect();
        if !self.grown {
            if names.len() < 2 {
                return;
            }
            self.grown = true;
            self.info.kind = CallKind::Group;
            // No longer the 1:1 chat: its messages and Rejoin would reach only one of them.
            // Teams can have named that one so far, so nothing until it names another.
            let pair = self.info.conversation_id.take();
            self.info.conversation_id = self
                .joined_chat
                .take()
                .filter(|chat| Some(chat) != pair.as_ref());
        }
        if !names.is_empty() {
            self.info.title = names.join(", ");
        }
    }

    /// Connected, also while the connection is being restored.
    pub fn is_live(&self) -> bool {
        matches!(
            self.state,
            CallState::Connected { .. } | CallState::Reconnecting { .. }
        )
    }

    /// Resume, whatever kind of call it is: meetings go on hold for another call.
    pub fn can_resume(&self) -> bool {
        self.is_live() && self.hold == HoldState::Local
    }

    pub fn held(&self) -> bool {
        self.hold != HoldState::Active
    }

    fn one_to_one_live(&self) -> bool {
        matches!(self.info.kind, CallKind::Direct)
            && matches!(self.state, CallState::Connected { .. })
    }

    /// Hold and Resume, as Teams offers them: 1:1 calls, unless the other side holds.
    pub fn can_hold(&self) -> bool {
        self.one_to_one_live() && self.hold != HoldState::Remote
    }

    pub fn can_transfer(&self) -> bool {
        self.one_to_one_live() && self.hold == HoldState::Active
    }

    /// The other person of a 1:1 call.
    pub fn peer(&self) -> Option<Tile> {
        self.tiles().into_iter().next()
    }

    /// Your meeting role from the roster, and whether you organize the meeting (organizer or
    /// co-organizer): as last listed.
    pub fn own_role(&self) -> (Option<MeetingRole>, bool) {
        self.own_role
    }

    /// Organizers, co-organizers and presenters admit from the lobby: Teams' default meeting
    /// option "Who can admit from the lobby" (as Rusty Teams). Not while you wait there yourself.
    pub fn can_admit(&self) -> bool {
        let own = self
            .own_mri
            .as_deref()
            .and_then(|own| self.roster.iter().find(|entry| entry.mri == own));
        let allowed = own.is_some_and(|entry| {
            entry.organizer
                || matches!(
                    entry.role,
                    Some(calling::MeetingRole::Organizer | calling::MeetingRole::Presenter)
                )
        });
        allowed && self.info.kind == CallKind::Meeting && self.can_react()
    }

    /// Breakout rooms are the organizer's, and set up in the main meeting, as in Rusty Teams.
    pub fn can_manage_rooms(&self) -> bool {
        self.can_manage() && self.is_live() && self.main_meeting.is_none()
    }

    /// People who can be sent to a breakout room, by MRI and name: those in the meeting, but not
    /// bots, phones or you.
    pub fn assignable(&self) -> Vec<(String, String)> {
        let present = self.tiles().into_iter().filter(|tile| {
            tile.caption.is_none()
                && !tile.mri.starts_with(BOT_PREFIX)
                && !tile.mri.starts_with("4:")
        });
        present.map(|tile| (tile.mri, tile.name)).collect()
    }

    /// Organizers and co-organizers mute everyone and remove people from a meeting, as in Rusty
    /// Teams (`can_manage` in `app-call-model`): presenters admit but do not moderate. Not
    /// while you wait in the lobby yourself.
    pub fn can_manage(&self) -> bool {
        let organizes = self
            .own_mri
            .as_deref()
            .and_then(|own| self.roster.iter().find(|entry| entry.mri == own))
            .is_some_and(|entry| {
                entry.organizer || entry.role == Some(calling::MeetingRole::Organizer)
            });
        organizes && self.info.kind == CallKind::Meeting && self.can_react()
    }

    /// "Mute Everyone" is offered while someone else in the call still has the microphone on.
    pub fn can_mute_everyone(&self) -> bool {
        self.can_manage()
            && self.roster.iter().any(|entry| {
                !entry.muted
                    && !entry.in_lobby
                    && Some(entry.mri.as_str()) != self.own_mri.as_deref()
            })
    }

    /// Hands and reactions need you in the call: connected (or reconnecting), not in the lobby.
    pub fn can_react(&self) -> bool {
        self.connected_since().is_some() && !self.lobby
    }

    /// Who waits in the lobby, as (mri, name), for those who may admit them.
    pub fn lobby_guests(&self) -> Vec<(String, String)> {
        if !self.can_admit() {
            return Vec::new();
        }
        self.roster
            .iter()
            .filter(|entry| entry.in_lobby && Some(entry.mri.as_str()) != self.own_mri.as_deref())
            .map(|entry| (entry.mri.clone(), self.name_of(&entry.mri)))
            .collect()
    }

    /// Camera and sharing need a connected call that is not on hold.
    pub fn media_ready(&self) -> bool {
        matches!(self.state, CallState::Connected { .. }) && !self.held() && !self.lobby
    }

    /// Someone else's screen fills the stage.
    pub fn content_on_stage(&self) -> bool {
        self.sharer.is_some()
    }

    /// "Name is sharing a whiteboard", as Rusty Teams' `whiteboard_label`: on the stage while
    /// no screen is shared there (a shared screen comes first).
    pub fn whiteboard_label(&self) -> Option<String> {
        if self.content_on_stage() {
            return None;
        }
        let share = self.whiteboard.as_ref()?;
        let name = share
            .presenter
            .as_deref()
            .and_then(|presenter| self.tiles().into_iter().find(|tile| tile.mri == presenter))
            .map(|tile| tile.name)
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| gettext("Someone"));
        Some(tr!("{name} is sharing a whiteboard", name = name))
    }

    /// Open in Browser shows when the shared whiteboard has a link.
    pub fn whiteboard_url(&self) -> Option<&str> {
        self.whiteboard.as_ref()?.url.as_deref()
    }

    /// More › Whiteboard: in a meeting you are in, not in its lobby (Rusty Teams'
    /// `can_open_whiteboard`).
    pub fn can_open_whiteboard(&self) -> bool {
        self.info.kind == CallKind::Meeting
            && matches!(
                self.state,
                CallState::Connected { .. } | CallState::Reconnecting { .. }
            )
            && !self.lobby
    }

    /// The videos to receive: everyone with a camera on, large while the gallery is small and
    /// nothing is shared, small otherwise.
    pub fn video_wants(&self) -> Vec<VideoWant> {
        let tiles = self.tiles();
        let detail = if tiles.len() <= LARGE_GALLERY_TILES && !self.content_on_stage() {
            TileDetail::Stage
        } else {
            TileDetail::Small
        };
        tiles
            .into_iter()
            .filter(|tile| tile.video)
            .map(|tile| VideoWant {
                mri: tile.mri,
                detail,
                width: 0,
            })
            .collect()
    }

    /// The microphone switch is drawn as on: not muted and able to send.
    pub fn mic_on(&self) -> bool {
        !self.muted && !self.listen_only
    }

    /// Live captions and the transcript belong to meetings you are in, as in Rusty Teams
    /// (`toggle_call_captions`): the engine needs the meeting's chat for its captions bot.
    pub fn can_caption(&self) -> bool {
        self.info.kind == CallKind::Meeting && self.can_react()
    }

    /// Organizers, co-organizers and presenters set the meeting's timer, as in Teams.
    pub fn can_edit_timer(&self) -> bool {
        let (role, organizer) = self.own_role;
        self.info.kind == CallKind::Meeting
            && self.can_react()
            && (organizer || matches!(role, Some(MeetingRole::Organizer | MeetingRole::Presenter)))
    }

    /// The header's sign that the meeting is recorded or transcribed (Rusty Teams'
    /// `recording_chip`), and whether it is the transcription alone.
    pub fn recording_label(&self) -> Option<(String, bool)> {
        match (self.recording, self.recording_audio_only, self.transcribing) {
            (true, true, _) => Some((gettext("Recording audio"), false)),
            (true, false, _) => Some((pgettext("call status", "Recording"), false)),
            (false, _, true) => Some((gettext("Transcribing"), true)),
            (false, _, false) => None,
        }
    }
}

/// A call made to consult the transfer target while the first call is on hold.
#[derive(Debug, Clone, PartialEq)]
pub struct Consult {
    pub target: crate::calls::Person,
    pub held_name: String,
    pub replacement: Option<Replacement>,
    pub transfer: ConsultTransfer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsultTransfer {
    Idle,
    Pending,
    Done,
}

impl Consult {
    pub fn new(target: crate::calls::Person, held_name: String) -> Consult {
        Consult {
            target,
            held_name,
            replacement: None,
            transfer: ConsultTransfer::Idle,
        }
    }

    /// Transfer works once the consult call is up and its link is known.
    pub fn ready_to_transfer(&self, model: &CallModel) -> bool {
        matches!(model.state, CallState::Connected { .. })
            && self.replacement.is_some()
            && self.transfer == ConsultTransfer::Idle
    }

    pub fn banner_text(&self) -> String {
        match self.transfer {
            ConsultTransfer::Idle => tr!("{name} is on hold", name = self.held_name),
            ConsultTransfer::Pending | ConsultTransfer::Done => {
                tr!(
                    "Transferring {name} to {target}…",
                    name = self.held_name,
                    target = self.target.name,
                )
            }
        }
    }
}

/// `0:05`, `12:34`, `1:02:03`, as Teams shows a call's length.
pub fn duration_text(duration: Duration) -> String {
    let seconds = duration.as_secs();
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes:02}:{seconds:02}")
    }
}

/// Lit segments for a WebRTC `audioLevel` (0..1 linear), on a dB scale from -60 dBFS: normal
/// speech lights about half of them.
pub fn segments(level: f32) -> u8 {
    if level.is_nan() || level <= 0. {
        return 0;
    }
    let db = 20. * level.min(1.).log10();
    let share = ((db - FLOOR_DB) / -FLOOR_DB).clamp(0., 1.);
    (share * f32::from(SEGMENTS)).floor() as u8
}

/// Teams echoes your own reaction back within this time (Rusty Teams' window).
const OWN_ECHO_WINDOW: std::time::Duration = std::time::Duration::from_secs(2);

/// Teams' meeting reactions as emoji.
pub fn reaction_emoji(reaction: &calling::Reaction) -> String {
    match reaction {
        calling::Reaction::Like => "\u{1F44D}",
        calling::Reaction::Heart => "\u{2764}\u{FE0F}",
        calling::Reaction::Applause => "\u{1F44F}",
        calling::Reaction::Laugh => "\u{1F606}",
        calling::Reaction::Surprised => "\u{1F62E}",
        calling::Reaction::Other(name) => name.as_str(),
    }
    .to_owned()
}

/// The raised hands in the order they went up (Teams' rank), as (mri, rank).
fn raised_hands(roster: &[calling::RosterEntry]) -> Vec<(String, u64)> {
    let mut hands: Vec<(String, u64)> = roster
        .iter()
        .filter_map(|entry| {
            entry
                .hand
                .as_ref()
                .map(|hand| (entry.mri.clone(), hand.rank))
        })
        .collect();
    hands.sort_by_key(|(_, rank)| *rank);
    hands
}

fn hand_place(hands: &[(String, u64)], mri: &str) -> Option<usize> {
    hands
        .iter()
        .position(|(raised, _)| raised == mri)
        .map(|index| index + 1)
}

/// The heading and text shown when a call ended by itself and can be tried again, as Teams
/// does. `None` for endings that just close the window.
pub fn end_screen(reason: &EndReason, kind: CallKind) -> Option<(String, String)> {
    match reason {
        EndReason::Dropped if matches!(kind, CallKind::Direct | CallKind::Test) => Some((
            gettext("Call dropped"),
            gettext(
                "Sorry we couldn't reconnect your call. Make sure you have an internet connection and try calling back.",
            ),
        )),
        EndReason::Dropped => Some((
            gettext("Call dropped"),
            gettext(
                "Sorry we couldn't get you back into the meeting. Make sure you have an internet connection and try to rejoin.",
            ),
        )),
        EndReason::Remote(EndKind::Removed) => Some((
            gettext("Removed from the call"),
            gettext("Someone just removed you from the call. You can try to rejoin."),
        )),
        _ => None,
    }
}

pub fn retry_label(kind: CallKind) -> String {
    match kind {
        CallKind::Direct | CallKind::Test => gettext("Call Back"),
        CallKind::Group | CallKind::Meeting => gettext("Rejoin"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calls::Person;

    fn direct() -> CallModel {
        CallModel::new(
            CallInfo {
                kind: CallKind::Direct,
                title: "Ana".to_owned(),
                conversation_id: Some("chat".to_owned()),
                people: vec![Person {
                    mri: "8:orgid:ana".to_owned(),
                    name: "Ana".to_owned(),
                }],
                incoming: false,
                video: false,
                meeting: None,
                thread_root: None,
            },
            DeviceChoice::SystemDefault,
            DeviceChoice::SystemDefault,
            MicSettings::default(),
            DeviceChoice::SystemDefault,
        )
    }

    #[test]
    fn a_meeting_and_a_group_room_are_joined_and_people_are_called() {
        let status = |kind: CallKind, people: usize, progress: Option<Progress>| {
            let mut model = direct();
            model.info.kind = kind;
            model.info.people.truncate(people);
            if let Some(progress) = progress {
                model.apply(CallUpdate::Progress(progress));
            }
            model.status(Instant::now())
        };
        assert_eq!(status(CallKind::Direct, 1, None), "Calling…");
        assert_eq!(status(CallKind::Group, 1, None), "Calling…");
        let ringing = Some(Progress::Ringing);
        assert_eq!(status(CallKind::Group, 1, ringing), "Ringing");
        assert_eq!(status(CallKind::Group, 0, None), "Joining…");
        assert_eq!(status(CallKind::Meeting, 0, None), "Joining…");
    }

    #[test]
    fn people_with_a_camera_on_are_asked_for_large_video_until_someone_shares() {
        let mut model = direct();
        model.apply(CallUpdate::OwnIdentity {
            mri: "8:orgid:me".to_owned(),
        });
        let entry = |mri: &str, has_video: bool| RosterEntry {
            mri: mri.to_owned(),
            display_name: mri.to_owned(),
            has_video,
            ..RosterEntry::default()
        };
        model.apply(CallUpdate::Roster(vec![
            entry("8:orgid:me", true),
            entry("8:orgid:ana", true),
            entry("8:orgid:ben", false),
        ]));
        assert_eq!(
            model.video_wants(),
            vec![VideoWant {
                mri: "8:orgid:ana".to_owned(),
                detail: TileDetail::Stage,
                width: 0,
            }]
        );
        assert_eq!(
            model.apply(CallUpdate::ScreenShare(Some("8:orgid:ben".to_owned()))),
            Changed::Share
        );
        assert_eq!(model.video_wants()[0].detail, TileDetail::Small);
    }

    #[test]
    fn the_lobby_shows_until_you_are_let_in() {
        let mut model = direct();
        model.apply(CallUpdate::State(CallState::Connected {
            since: Instant::now(),
        }));
        assert_eq!(model.apply(CallUpdate::Lobby(true)), Changed::Status);
        assert_eq!(model.status(Instant::now()), lobby());
        assert!(!model.media_ready());
        model.apply(CallUpdate::Lobby(false));
        assert_eq!(model.status(Instant::now()), "00:00");
        assert!(model.media_ready());
    }

    fn board(presenter: Option<&str>, url: Option<&str>) -> CallUpdate {
        CallUpdate::Whiteboard(Some(calling::ContentShare {
            session_id: "board".to_owned(),
            presenter: presenter.map(str::to_owned),
            subject: "Whiteboard".to_owned(),
            url: url.map(str::to_owned),
            whiteboard: true,
        }))
    }

    #[test]
    fn a_shared_whiteboard_names_its_presenter_and_yields_to_a_shared_screen() {
        let mut model = direct();
        assert_eq!(model.whiteboard_label(), None);
        assert_eq!(
            model.apply(board(Some("8:orgid:ana"), Some("https://example.com/b"))),
            Changed::Share
        );
        assert_eq!(
            model.whiteboard_label().as_deref(),
            Some("Ana is sharing a whiteboard")
        );
        assert_eq!(model.whiteboard_url(), Some("https://example.com/b"));
        model.sharer = Some("8:orgid:ana".to_owned());
        assert_eq!(
            model.whiteboard_label(),
            None,
            "the shared screen comes first"
        );
        model.sharer = None;
        model.apply(board(Some("8:orgid:unknown"), None));
        assert_eq!(
            model.whiteboard_label().as_deref(),
            Some("Someone is sharing a whiteboard")
        );
        assert_eq!(
            model.whiteboard_url(),
            None,
            "no Open in Browser without a link"
        );
        model.apply(CallUpdate::Whiteboard(None));
        assert_eq!(model.whiteboard_label(), None);
        assert_eq!(
            model.apply(CallUpdate::WhiteboardUrl(
                "https://example.com/new".to_owned()
            )),
            Changed::WhiteboardUrl("https://example.com/new".to_owned())
        );
    }

    #[test]
    fn the_whiteboard_menu_is_for_a_meeting_you_are_in() {
        let mut model = direct();
        model.apply(CallUpdate::State(CallState::Connected {
            since: Instant::now(),
        }));
        assert!(!model.can_open_whiteboard(), "not in a 1:1 call");
        model.info.kind = CallKind::Meeting;
        assert!(model.can_open_whiteboard());
        model.apply(CallUpdate::Lobby(true));
        assert!(!model.can_open_whiteboard(), "not from the lobby");
        model.apply(CallUpdate::Lobby(false));
        model.apply(CallUpdate::State(CallState::Ended {
            reason: EndReason::LocalHangup,
        }));
        assert!(!model.can_open_whiteboard(), "not once it ended");
    }

    #[test]
    fn hold_and_transfer_are_for_connected_one_to_one_calls() {
        let mut model = direct();
        assert!(!model.can_hold() && !model.can_transfer());
        model.apply(CallUpdate::State(CallState::Connected {
            since: Instant::now(),
        }));
        assert!(model.can_hold() && model.can_transfer());
        model.apply(CallUpdate::Hold(HoldState::Local));
        assert!(model.can_hold(), "Resume stays");
        assert!(!model.can_transfer());
        model.apply(CallUpdate::Hold(HoldState::Remote));
        assert!(!model.can_hold());
    }

    #[test]
    fn a_closed_room_leads_back_unless_you_left() {
        let closed = EndReason::Remote(calling::EndKind::RoomClosed);
        let main = crate::calls::demo::meeting_target(None);
        let planning = CallInfo::of_meeting(crate::calls::demo::room_target());
        let joined = |info| {
            let system = DeviceChoice::SystemDefault;
            CallModel::new(
                info,
                system.clone(),
                system.clone(),
                MicSettings::default(),
                system,
            )
        };
        let room = || {
            let mut model = joined(planning.clone());
            let changed = model.apply(CallUpdate::BreakoutRoom { main: main.clone() });
            assert_eq!(changed, Changed::Room);
            model
        };
        let mut back = room();
        back.follow_closed_room(&closed);
        assert_eq!(back.moving.unwrap().info.meeting, Some(main.clone()));
        let mut left = room();
        left.leaving = true;
        left.follow_closed_room(&closed);
        assert!(left.moving.is_none());
        let mut dropped = room();
        dropped.follow_closed_room(&EndReason::Dropped);
        assert!(dropped.moving.is_none());
        let mut meeting = joined(planning.clone());
        meeting.follow_closed_room(&closed);
        assert!(meeting.moving.is_none(), "not a room");
    }

    #[test]
    fn a_one_to_one_call_that_gains_people_is_a_group_call_with_their_chat() {
        let entry = |id: &str, name: &str| RosterEntry {
            mri: crate::calls::user_mri(id),
            display_name: name.to_owned(),
            ..RosterEntry::default()
        };
        let mut model = direct();
        let alone = model.chat_id();
        model.apply(CallUpdate::Roster(vec![entry("ana", "Ana")]));
        model.apply(CallUpdate::MeetingChat("19:everybody@thread.v2".into()));
        assert_eq!(model.info.kind, CallKind::Direct);
        assert_eq!(model.chat_id(), alone);
        model.apply(CallUpdate::Roster(vec![
            entry("ana", "Ana"),
            entry("ben", "Ben"),
        ]));
        assert_eq!(model.info.kind, CallKind::Group);
        assert_eq!(model.info.title, "Ana, Ben");
        assert_eq!(model.chat_id().as_deref(), Some("19:everybody@thread.v2"));
        assert_eq!(model.info.conversation_id, model.chat_id());
        // The chat can also come after the person.
        model.apply(CallUpdate::MeetingChat("19:later@thread.v2".into()));
        assert_eq!(model.chat_id().as_deref(), Some("19:later@thread.v2"));
        model.apply(CallUpdate::Roster(vec![entry("ben", "Ben")]));
        assert_eq!(model.info.title, "Ben");
    }

    #[test]
    fn a_group_call_does_not_write_to_the_one_to_one_chat() {
        let entry = |id: &str| RosterEntry {
            mri: crate::calls::user_mri(id),
            display_name: id.to_owned(),
            ..RosterEntry::default()
        };
        let mut model = direct();
        model.info.conversation_id = Some("19:pair@unq.gbl.spaces".into());
        model.apply(CallUpdate::MeetingChat("19:pair@unq.gbl.spaces".into()));
        model.apply(CallUpdate::Roster(vec![entry("ana"), entry("ben")]));
        assert_eq!(model.info.kind, CallKind::Group);
        assert_eq!(model.chat_id(), None);
        model.apply(CallUpdate::MeetingChat("19:everybody@thread.v2".into()));
        assert_eq!(model.chat_id().as_deref(), Some("19:everybody@thread.v2"));
    }

    #[test]
    fn a_recording_bot_does_not_make_a_group_call() {
        let mut model = direct();
        let title = model.info.title.clone();
        let entry = |mri: &str, name: &str| RosterEntry {
            mri: mri.to_owned(),
            display_name: name.to_owned(),
            ..RosterEntry::default()
        };
        model.apply(CallUpdate::Roster(vec![
            entry("8:orgid:ana", "Ana"),
            entry("28:recorder", "Recorder"),
        ]));
        assert_eq!(model.info.kind, CallKind::Direct);
        assert_eq!(model.info.title, title);
    }

    #[test]
    fn a_meeting_on_hold_can_be_resumed_but_not_put_on_hold_by_hand() {
        let mut model = direct();
        model.info.kind = CallKind::Meeting;
        model.apply(CallUpdate::State(CallState::Connected {
            since: std::time::Instant::now(),
        }));
        assert!(!model.can_hold() && !model.can_resume());
        model.apply(CallUpdate::Hold(HoldState::Local));
        assert!(!model.can_hold() && model.can_resume());
    }

    #[test]
    fn a_consult_transfers_once_connected_with_a_link() {
        let mut model = direct();
        let mut consult = Consult::new(
            Person {
                mri: "8:orgid:ben".to_owned(),
                name: "Ben".to_owned(),
            },
            "Ana".to_owned(),
        );
        assert_eq!(consult.banner_text(), "Ana is on hold");
        model.apply(CallUpdate::State(CallState::Connected {
            since: Instant::now(),
        }));
        assert!(!consult.ready_to_transfer(&model));
        let link = Replacement::of_call("link");
        assert_eq!(
            model.apply(CallUpdate::ReplacementLink(link.clone())),
            Changed::Replacement(link.clone())
        );
        consult.replacement = Some(link);
        assert!(consult.ready_to_transfer(&model));
        consult.transfer = ConsultTransfer::Pending;
        assert_eq!(consult.banner_text(), "Transferring Ana to Ben…");
        assert!(!consult.ready_to_transfer(&model));
    }

    #[test]
    fn camera_and_sharing_wait_for_a_connected_call_off_hold() {
        let mut model = direct();
        assert!(!model.media_ready());
        model.apply(CallUpdate::State(CallState::Connected {
            since: Instant::now(),
        }));
        assert!(model.media_ready());
        model.apply(CallUpdate::Hold(HoldState::Local));
        assert!(!model.media_ready());
    }

    #[test]
    fn an_outgoing_call_says_calling_then_ringing_then_counts() {
        let mut model = direct();
        let now = Instant::now();
        assert_eq!(model.status(now), calling());
        assert_eq!(model.tiles()[0].caption, Some(calling()));
        model.apply(CallUpdate::Progress(Progress::Ringing));
        assert_eq!(model.status(now), ringing());
        assert!(model.ringing_out());
        model.apply(CallUpdate::State(CallState::Connected { since: now }));
        assert!(!model.ringing_out());
        assert_eq!(model.status(now + Duration::from_secs(65)), "01:05");
        assert_eq!(model.tiles()[0].caption, None);
    }

    #[test]
    fn hold_and_reconnecting_replace_the_timer() {
        let mut model = direct();
        let now = Instant::now();
        model.apply(CallUpdate::State(CallState::Reconnecting { since: now }));
        assert_eq!(model.status(now), reconnecting());
        model.apply(CallUpdate::Hold(HoldState::Remote));
        assert_eq!(model.status(now), you_on_hold());
    }

    #[test]
    fn the_roster_replaces_the_people_called_and_leaves_me_out() {
        let mut model = direct();
        model.apply(CallUpdate::OwnIdentity {
            mri: "8:orgid:me".to_owned(),
        });
        model.apply(CallUpdate::Roster(vec![
            RosterEntry {
                mri: "8:orgid:me".to_owned(),
                display_name: "Me".to_owned(),
                ..RosterEntry::default()
            },
            RosterEntry {
                mri: "8:orgid:ana".to_owned(),
                display_name: String::new(),
                muted: true,
                ..RosterEntry::default()
            },
        ]));
        assert_eq!(
            model.apply(CallUpdate::Speakers(vec!["8:orgid:ana".to_owned()])),
            Changed::People
        );
        let tiles = model.tiles();
        assert_eq!(tiles.len(), 1);
        assert_eq!(tiles[0].name, "Ana");
        assert_eq!(tiles[0].user_id.as_deref(), Some("ana"));
        assert!(tiles[0].muted && tiles[0].speaking);
        assert_eq!(
            model.apply(CallUpdate::Speakers(vec!["8:orgid:ana".to_owned()])),
            Changed::Nothing
        );
    }

    #[test]
    fn muting_silences_the_level_row() {
        let mut model = direct();
        model.apply(CallUpdate::Levels {
            local: 0.1,
            remote: 0.,
        });
        assert!(segments(model.local_level) > 0);
        model.apply(CallUpdate::Muted(true));
        model.apply(CallUpdate::Levels {
            local: 0.1,
            remote: 0.,
        });
        assert_eq!(segments(model.local_level), 0);
        assert!(!model.mic_on());
    }

    #[test]
    fn level_segments_follow_a_db_scale() {
        assert_eq!(segments(0.), 0);
        assert_eq!(segments(f32::NAN), 0);
        assert_eq!(segments(1.), SEGMENTS);
        assert_eq!(segments(0.000_5), 0);
        let speech = segments(0.05);
        assert!((7..=11).contains(&speech), "{speech}");
    }

    #[test]
    fn call_lengths_read_like_teams() {
        assert_eq!(duration_text(Duration::from_secs(5)), "00:05");
        assert_eq!(duration_text(Duration::from_secs(754)), "12:34");
        assert_eq!(duration_text(Duration::from_secs(3723)), "1:02:03");
    }

    #[test]
    fn only_dropped_and_removed_calls_keep_the_window_open() {
        assert!(end_screen(&EndReason::LocalHangup, CallKind::Direct).is_none());
        assert!(end_screen(&EndReason::Remote(EndKind::Normal), CallKind::Direct).is_none());
        let (heading, _) = end_screen(&EndReason::Dropped, CallKind::Direct).expect("screen");
        assert_eq!(heading, "Call dropped");
        assert_eq!(retry_label(CallKind::Direct), "Call Back");
        assert_eq!(retry_label(CallKind::Group), "Rejoin");
    }

    #[test]
    fn raised_hands_show_their_place_and_your_reaction_shows_once() {
        let mut model = direct();
        model.apply(CallUpdate::OwnIdentity {
            mri: "8:orgid:me".to_owned(),
        });
        let entry = |mri: &str, rank: Option<u64>| RosterEntry {
            mri: mri.to_owned(),
            display_name: mri.to_owned(),
            hand: rank.map(|rank| calling::PublishedState {
                state_id: format!("hand-{rank}"),
                rank,
            }),
            ..RosterEntry::default()
        };
        model.apply(CallUpdate::Roster(vec![
            entry("8:orgid:me", None),
            entry("8:orgid:ana", Some(9)),
            entry("8:orgid:ben", Some(4)),
        ]));
        let places: Vec<Option<usize>> = model.tiles().iter().map(|tile| tile.hand).collect();
        assert_eq!(places, vec![Some(2), Some(1)]);

        assert_eq!(
            model.sent_reaction(calling::Reaction::Heart),
            Changed::Reaction {
                name: "You".to_owned(),
                emoji: "\u{2764}\u{FE0F}".to_owned(),
            }
        );
        let echo = CallUpdate::Reaction {
            mri: "8:orgid:me".to_owned(),
            reaction: calling::Reaction::Heart,
        };
        assert_eq!(model.apply(echo.clone()), Changed::Nothing);
        // A second heart from you, not sent from here, shows.
        assert!(matches!(model.apply(echo), Changed::Reaction { .. }));
        assert_eq!(
            model.apply(CallUpdate::Reaction {
                mri: "8:orgid:ana".to_owned(),
                reaction: calling::Reaction::Applause,
            }),
            Changed::Reaction {
                name: "8:orgid:ana".to_owned(),
                emoji: "\u{1F44F}".to_owned(),
            }
        );
    }

    #[test]
    fn organizers_mute_and_remove_but_presenters_and_attendees_do_not() {
        let entry = |mri: &str, role, muted, in_lobby| RosterEntry {
            mri: mri.to_owned(),
            display_name: mri.to_owned(),
            role: Some(role),
            muted,
            in_lobby,
            ..RosterEntry::default()
        };
        let in_meeting = |own_role| {
            let mut model = direct();
            model.info.kind = CallKind::Meeting;
            model.apply(CallUpdate::OwnIdentity {
                mri: "8:orgid:me".to_owned(),
            });
            model.apply(CallUpdate::State(CallState::Connected {
                since: std::time::Instant::now(),
            }));
            model.apply(CallUpdate::Roster(vec![
                entry("8:orgid:me", own_role, false, false),
                entry("8:orgid:ana", calling::MeetingRole::Attendee, false, false),
                entry("8:orgid:ben", calling::MeetingRole::Attendee, true, false),
            ]));
            model
        };
        for role in [
            calling::MeetingRole::Presenter,
            calling::MeetingRole::Attendee,
        ] {
            let model = in_meeting(role);
            assert!(!model.can_manage() && !model.can_mute_everyone());
            assert!(
                model
                    .tiles()
                    .iter()
                    .all(|tile| !tile.can_mute && !tile.can_remove)
            );
        }
        let mut model = in_meeting(calling::MeetingRole::Organizer);
        assert!(model.can_manage() && model.can_mute_everyone());
        // Only the unmuted can be muted; both can be removed; you are not among the tiles.
        let flags: Vec<_> = model
            .tiles()
            .iter()
            .map(|tile| (tile.can_mute, tile.can_remove))
            .collect();
        assert_eq!(flags, vec![(true, true), (false, true)]);
        // Everyone else already muted: nothing left for "Mute Everyone".
        model.apply(CallUpdate::Roster(vec![
            entry("8:orgid:me", calling::MeetingRole::Organizer, false, false),
            entry("8:orgid:ben", calling::MeetingRole::Attendee, true, false),
            entry("8:orgid:zed", calling::MeetingRole::Attendee, false, true),
        ]));
        assert!(!model.can_mute_everyone());
        // Not in a lobby yourself, and not outside meetings.
        model.apply(CallUpdate::Lobby(true));
        assert!(!model.can_manage());
        let mut call = in_meeting(calling::MeetingRole::Organizer);
        call.info.kind = CallKind::Group;
        assert!(!call.can_manage());
    }

    #[test]
    fn presenters_see_the_lobby_and_attendees_do_not() {
        let mut model = direct();
        model.info.kind = CallKind::Meeting;
        model.apply(CallUpdate::OwnIdentity {
            mri: "8:orgid:me".to_owned(),
        });
        model.apply(CallUpdate::State(CallState::Connected {
            since: std::time::Instant::now(),
        }));
        let roster = |role: calling::MeetingRole| {
            vec![
                RosterEntry {
                    mri: "8:orgid:me".to_owned(),
                    display_name: "Me".to_owned(),
                    role: Some(role),
                    ..RosterEntry::default()
                },
                RosterEntry {
                    mri: "8:orgid:guest".to_owned(),
                    display_name: "Guest".to_owned(),
                    in_lobby: true,
                    ..RosterEntry::default()
                },
            ]
        };
        model.apply(CallUpdate::Roster(roster(calling::MeetingRole::Attendee)));
        assert!(model.lobby_guests().is_empty());
        model.apply(CallUpdate::Roster(roster(calling::MeetingRole::Presenter)));
        assert_eq!(
            model.lobby_guests(),
            vec![("8:orgid:guest".to_owned(), "Guest".to_owned())]
        );
        assert!(model.tiles().iter().all(|tile| tile.mri != "8:orgid:guest"));
    }

    #[test]
    fn the_chat_panel_shows_the_meetings_chat_once_known() {
        let thread = || CallUpdate::MeetingChat("19:meeting_x@thread.v2".to_owned());
        let mut model = direct();
        assert_eq!(model.apply(thread()), Changed::Nothing);
        assert_eq!(model.chat_id().as_deref(), Some("chat"));
        model.info.kind = CallKind::Meeting;
        assert_eq!(model.apply(thread()), Changed::Chat);
        assert_eq!(model.chat_id().as_deref(), Some("19:meeting_x@thread.v2"));
    }

    #[test]
    fn your_hand_follows_the_roster_and_waits_for_the_call() {
        let mut model = direct();
        model.info.kind = CallKind::Meeting;
        model.apply(CallUpdate::OwnIdentity {
            mri: "8:orgid:me".to_owned(),
        });
        assert!(!model.can_react());
        model.apply(CallUpdate::State(CallState::Connected {
            since: std::time::Instant::now(),
        }));
        model.apply(CallUpdate::Lobby(true));
        assert!(!model.can_react());
        model.apply(CallUpdate::Lobby(false));
        assert!(model.can_react());
        model.apply(CallUpdate::OwnHand(Some(1)));
        assert!(model.own_hand);
        // The organizer lowers it: only the roster says so.
        model.apply(CallUpdate::Roster(vec![RosterEntry {
            mri: "8:orgid:me".to_owned(),
            ..RosterEntry::default()
        }]));
        assert!(!model.own_hand);
    }

    #[test]
    fn captions_belong_to_meetings_you_are_in_and_reach_the_band_and_transcript() {
        let caption = |text: &str| {
            CallUpdate::Caption(calling::CaptionEntry {
                id: "u1".to_owned(),
                id_source: calling::captions::CaptionIdSource::Utterance,
                user_id: "8:orgid:ana".to_owned(),
                display_name: "Ana".to_owned(),
                text: text.to_owned(),
                is_final: Some(false),
            })
        };
        let mut model = direct();
        model.apply(CallUpdate::State(CallState::Connected {
            since: Instant::now(),
        }));
        assert!(!model.can_caption(), "not in a 1:1 call");
        model.info.kind = CallKind::Meeting;
        assert!(model.can_caption());
        model.apply(CallUpdate::Lobby(true));
        assert!(!model.can_caption(), "not from the lobby");
        model.apply(CallUpdate::Lobby(false));
        assert_eq!(model.apply(caption("Hi")), Changed::Nothing, "off");
        assert_eq!(
            model.apply(CallUpdate::Captions(calling::CaptionState::On)),
            Changed::Captions
        );
        assert_eq!(model.apply(caption("Hi")), Changed::Caption(0));
        assert_eq!(model.apply(caption("Hi there")), Changed::Caption(0));
        assert_eq!(model.captions.transcript()[0].text, "Hi there");
        assert_eq!(model.captions.visible(Instant::now()).len(), 1);
    }

    #[test]
    fn recording_wins_over_transcription_in_the_header() {
        let mut model = direct();
        assert_eq!(model.recording_label(), None);
        assert_eq!(
            model.apply(CallUpdate::Transcribing(true)),
            Changed::Recording
        );
        assert_eq!(
            model.recording_label(),
            Some(("Transcribing".to_owned(), true))
        );
        model.apply(CallUpdate::Recording(true));
        assert_eq!(
            model.recording_label(),
            Some(("Recording".to_owned(), false))
        );
        model.apply(CallUpdate::RecordingAudioOnly(true));
        assert_eq!(
            model.recording_label(),
            Some(("Recording audio".to_owned(), false))
        );
        model.apply(CallUpdate::Recording(false));
        model.apply(CallUpdate::Transcribing(false));
        assert_eq!(model.recording_label(), None);
    }

    #[test]
    fn the_recording_notice_waits_for_your_answer() {
        let mut model = direct();
        assert_eq!(
            model.apply(CallUpdate::ConsentRequired(true)),
            Changed::Consent
        );
        assert!(model.consent_required);
        model.apply(CallUpdate::ConsentRequired(false));
        assert!(!model.consent_required);
        assert_eq!(
            notice_text("calls.notice.consent_first"),
            "Accept the recording notice first"
        );
    }

    #[test]
    fn an_unmuted_user_is_unheard_until_the_microphone_records() {
        let mut model = direct();
        assert_eq!(model.unheard(), None);
        assert_eq!(
            model.apply(CallUpdate::Microphone(calling::MicStatus::Starting)),
            Changed::Muted
        );
        assert_eq!(
            model.unheard().as_deref(),
            Some("Your microphone is still starting, others cannot hear you yet")
        );
        model.apply(CallUpdate::Muted(true));
        assert_eq!(model.unheard(), None);
        model.apply(CallUpdate::Muted(false));
        model.apply(CallUpdate::Microphone(
            calling::MicStatus::FailedWhileSharing,
        ));
        assert!(model.unheard().unwrap().contains("while sharing sound"));
        model.apply(CallUpdate::Microphone(calling::MicStatus::Ready));
        assert_eq!(model.unheard(), None);
    }

    #[test]
    fn presenters_set_the_timer_and_everyone_sees_it_until_it_is_cancelled() {
        let mut model = direct();
        model.apply(CallUpdate::State(CallState::Connected {
            since: Instant::now(),
        }));
        assert!(!model.can_edit_timer(), "not in a 1:1 call");
        model.info.kind = CallKind::Meeting;
        model.own_role = (Some(MeetingRole::Attendee), false);
        assert!(!model.can_edit_timer());
        model.own_role = (Some(MeetingRole::Presenter), false);
        assert!(model.can_edit_timer());
        let step = |timer: Option<&calling::MeetingTimerState>, action, sequence| {
            calling::meeting_timer::apply_action(timer, action, sequence, 0).expect("a change")
        };
        let start = calling::MeetingTimerAction::Start {
            duration_ms: 60_000,
        };
        let started = step(None, start, 1);
        assert_eq!(
            model.apply(CallUpdate::MeetingTimer(started.clone())),
            Changed::Timer
        );
        assert!(model.timer.is_some());
        let over = step(Some(&started), calling::MeetingTimerAction::Cancel, 2);
        model.apply(CallUpdate::MeetingTimer(over));
        assert!(model.timer.is_none());
    }

    /// Every key `calling::notices` declares, read from its source so a new one is not missed.
    #[test]
    fn every_engine_notice_has_a_text() {
        let source = include_str!("../../../../calling/src/notices.rs");
        let keys: Vec<&str> = source
            .lines()
            .filter_map(|line| line.trim().strip_prefix("pub const "))
            .filter_map(|line| line.split_once(": &str = \""))
            .filter_map(|(_, rest)| rest.strip_suffix("\";"))
            .collect();
        assert!(keys.len() > 60, "{keys:?}");
        for key in keys {
            let text = notice_text(key);
            assert!(
                !text.contains("calls.notice") && text != generic_notice(),
                "{key}: {text}"
            );
        }
    }

    #[test]
    fn notice_details_fill_the_text() {
        use calling::notices::*;
        assert_eq!(
            notice_text(&notice_with_two_details(
                DEVICE_DISCONNECTED_USING_NOTICE,
                "USB Headset",
                "Built-in Audio"
            )),
            "USB Headset disconnected. Using Built-in Audio."
        );
        assert_eq!(
            notice_text(&notice_with_detail(CAMERA_START_NOTICE, "device busy")),
            "Camera could not start: device busy"
        );
        assert_eq!(
            notice_text(&notice_with_detail(
                SCREEN_SHARE_STOPPED_NOTICE,
                STOP_REASON_SYSTEM
            )),
            "Screen share stopped: the system stopped the capture"
        );
        assert_eq!(
            notice_text(SHARE_STOPPED_GROUP_CALL_NOTICE),
            "Screen sharing stopped when the call became a group call"
        );
        assert_eq!(notice_text("Plain text"), "Plain text");
        assert_eq!(notice_text("calls.notice.unknown"), generic_notice());
    }
}
