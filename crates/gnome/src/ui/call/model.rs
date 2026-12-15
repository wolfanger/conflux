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
use crate::calls::{CallInfo, CallKind};

pub const CALLING: &str = "Calling…";
pub const RINGING: &str = "Ringing";
pub const CONNECTING: &str = "Connecting…";
pub const RECONNECTING: &str = "Reconnecting…";
pub const ON_HOLD: &str = "On hold";
pub const YOU_ON_HOLD: &str = "You're on hold";
pub const LOBBY: &str = "Waiting in the lobby…";
pub const NO_MICROPHONE: &str = "No microphone found";
pub const NO_CAMERA: &str = "No camera found";
/// The English text of an engine notice about muting or removing people; other notices pass
/// through unchanged. The texts are Rusty Teams' (`calls.notice.*` in `en.yml`).
pub fn notice_text(notice: &str) -> &str {
    match notice {
        "calls.notice.mute_participant_failed" => "Could not mute that person",
        "calls.notice.mute_all_failed" => "Could not mute everyone",
        "calls.notice.remove_participant_failed" => "Could not remove that person",
        "calls.notice.caption_language_failed" => "Could not change the spoken language",
        "calls.notice.consent_first" => "Accept the recording notice first",
        "calls.notice.recording_join_failed" => "The recording service could not join",
        "calls.notice.confirm_recording_failed" => "Could not confirm the recording notice",
        "calls.notice.recording_not_started" => "The recording did not start",
        "calls.notice.recording_start_failed" => "The recording could not start",
        "calls.notice.recording_stop_failed" => "The recording could not be stopped",
        other => other,
    }
}

/// Up to this many people get the large video, as in Rusty Teams' gallery.
const LARGE_GALLERY_TILES: usize = 4;
/// Lit segments of the microphone level row, as in Teams.
pub const SEGMENTS: u8 = 17;
const FLOOR_DB: f32 = -60.;

/// Which parts of the window an update touched.
#[derive(Debug, Clone, PartialEq, Eq)]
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
    /// The link a consulted transfer replaces.
    Replacement(Replacement),
    Notice(String),
    /// Your hand went up or down.
    Hand,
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
    Ended(EndReason),
}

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
    pub caption: Option<&'static str>,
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
    pub state: CallState,
    pub progress: Option<Progress>,
    pub muted: bool,
    pub listen_only: bool,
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
            own_hand: false,
            meeting_chat: None,
            own_reactions: Vec::new(),
            speakers: Vec::new(),
            local_level: 0.,
            hold: HoldState::Active,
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
            CallUpdate::ReplacementLink(replacement) => Changed::Replacement(replacement),
            CallUpdate::Notice(text) => Changed::Notice(text),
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
            _ => Changed::Nothing,
        }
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

    fn connecting_text(&self) -> &'static str {
        match (self.info.kind, self.progress) {
            _ if self.info.incoming => CONNECTING,
            (CallKind::Test, _) => CALLING,
            (_, Some(Progress::Ringing)) => RINGING,
            _ => CALLING,
        }
    }

    /// The title bar's second line: progress, the call's length or the hold state.
    pub fn status(&self, now: Instant) -> String {
        match self.hold {
            HoldState::Local => return ON_HOLD.to_owned(),
            HoldState::Remote => return YOU_ON_HOLD.to_owned(),
            HoldState::Active => {}
        }
        if self.lobby {
            return LOBBY.to_owned();
        }
        match &self.state {
            CallState::Idle | CallState::Connecting => self.connecting_text().to_owned(),
            CallState::Connected { since } => duration_text(now.saturating_duration_since(*since)),
            CallState::Reconnecting { .. } => RECONNECTING.to_owned(),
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
            name: "You".to_owned(),
            emoji,
        }
    }

    /// "You", or their name from the roster or the call's people.
    pub fn name_of(&self, mri: &str) -> String {
        if self.own_mri.as_deref() == Some(mri) {
            return "You".to_owned();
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
            .unwrap_or_else(|| "Someone".to_owned())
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
                caption,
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

    /// The header's sign that the meeting is recorded or transcribed (Rusty Teams'
    /// `recording_chip`), and whether it is the transcription alone.
    pub fn recording_label(&self) -> Option<(&'static str, bool)> {
        match (self.recording, self.recording_audio_only, self.transcribing) {
            (true, true, _) => Some(("Recording audio", false)),
            (true, false, _) => Some(("Recording", false)),
            (false, _, true) => Some(("Transcribing", true)),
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
            ConsultTransfer::Idle => format!("{} is on hold", self.held_name),
            ConsultTransfer::Pending | ConsultTransfer::Done => {
                format!("Transferring {} to {}…", self.held_name, self.target.name)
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
pub fn end_screen(reason: &EndReason, kind: CallKind) -> Option<(&'static str, &'static str)> {
    match reason {
        EndReason::Dropped if matches!(kind, CallKind::Direct | CallKind::Test) => Some((
            "Call dropped",
            "Sorry we couldn't reconnect your call. Make sure you have an internet connection and try calling back.",
        )),
        EndReason::Dropped => Some((
            "Call dropped",
            "Sorry we couldn't get you back into the meeting. Make sure you have an internet connection and try to rejoin.",
        )),
        EndReason::Remote(EndKind::Removed) => Some((
            "Removed from the call",
            "Someone just removed you from the call. You can try to rejoin.",
        )),
        _ => None,
    }
}

pub fn retry_label(kind: CallKind) -> &'static str {
    match kind {
        CallKind::Direct | CallKind::Test => "Call Back",
        CallKind::Group | CallKind::Meeting => "Rejoin",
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
        assert_eq!(model.status(Instant::now()), LOBBY);
        assert!(!model.media_ready());
        model.apply(CallUpdate::Lobby(false));
        assert_eq!(model.status(Instant::now()), "00:00");
        assert!(model.media_ready());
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
        assert_eq!(model.status(now), CALLING);
        assert_eq!(model.tiles()[0].caption, Some(CALLING));
        model.apply(CallUpdate::Progress(Progress::Ringing));
        assert_eq!(model.status(now), RINGING);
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
        assert_eq!(model.status(now), RECONNECTING);
        model.apply(CallUpdate::Hold(HoldState::Remote));
        assert_eq!(model.status(now), YOU_ON_HOLD);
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
                user_id: "8:orgid:ana".to_owned(),
                display_name: "Ana".to_owned(),
                text: text.to_owned(),
                is_final: false,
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
        assert_eq!(model.recording_label(), Some(("Transcribing", true)));
        model.apply(CallUpdate::Recording(true));
        assert_eq!(model.recording_label(), Some(("Recording", false)));
        model.apply(CallUpdate::RecordingAudioOnly(true));
        assert_eq!(model.recording_label(), Some(("Recording audio", false)));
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
}
