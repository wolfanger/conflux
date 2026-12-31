//! Calls without the UI: who a chat calls, the saved devices and microphone settings, and the
//! service that places and answers calls. Live calls run on the `calling` crate's engine
//! ([`launcher`]), demo calls on a script ([`demo`]). Both hand the UI the same
//! [`calling::CallHandle`]: commands in, updates out.

pub mod demo;
pub mod effects;
pub mod launcher;
pub mod meeting;
pub mod ringer;
pub mod sounds;

use crate::i18n::gettext;
use std::sync::Arc;

use calling::{
    AcceptMode, CallHandle, CallSpec, Callee, DeviceChoice, DeviceLists, MicSettings, NoiseMode,
};
use store::{ChatRecord, Store};

pub const ORGID_PREFIX: &str = "8:orgid:";
pub const ECHO_MRI: &str = calling::signaling::ECHO_BOT_MRI;
/// Teams' names for the Echo test call.
pub fn test_call_title() -> String {
    gettext("Test call")
}

pub fn echo_name() -> String {
    gettext("Teams echo")
}

const ONE_ON_ONE_KIND: &str = "oneOnOne";
const GROUP_KIND: &str = "group";
pub const NOTES_PREFIX: &str = "48:notes";

/// Store meta keys, the same as the Rusty Teams app uses.
pub const INPUT_KEY: &str = "call_input";
pub const OUTPUT_KEY: &str = "call_output";
pub const CAMERA_KEY: &str = "call_camera";
const MIC_KEY: &str = "call_mic";
/// The app's own settings in the account's cache: Switch Account keeps them.
pub const SETTINGS: [&str; 9] = [
    INPUT_KEY,
    OUTPUT_KEY,
    CAMERA_KEY,
    MIC_KEY,
    ringer::META_KEY,
    meeting::OPTIONS_KEY,
    effects::BACKGROUND_KEY,
    effects::CUSTOM_BACKGROUNDS_KEY,
    effects::EFFECTS_KEY,
];
const DEFAULT_DEVICE: &str = "default";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Person {
    pub mri: String,
    pub name: String,
}

impl Person {
    /// The directory id, for the avatar.
    pub fn user_id(&self) -> Option<&str> {
        self.mri.strip_prefix(ORGID_PREFIX)
    }
}

pub fn user_mri(user_id: &str) -> String {
    if user_id.starts_with("8:") || user_id.starts_with("28:") {
        user_id.to_owned()
    } else {
        format!("{ORGID_PREFIX}{user_id}")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallKind {
    /// The Echo test call.
    Test,
    Direct,
    Group,
    Meeting,
}

/// What is known when a call starts. The engine's roster replaces `people` once connected.
#[derive(Debug, Clone, PartialEq)]
pub struct CallInfo {
    pub kind: CallKind,
    pub title: String,
    pub conversation_id: Option<String>,
    pub people: Vec<Person>,
    pub incoming: bool,
    /// Starts with the camera on: a video call, or a ring answered with video.
    pub video: bool,
    /// The meeting to join, for `CallKind::Meeting`.
    pub meeting: Option<calling::MeetingTarget>,
    /// The channel post whose replies are a channel meeting's chat, from its join link.
    pub thread_root: Option<String>,
}

/// The organizer opened or closed the breakout rooms: this call ends and `info` is joined.
#[derive(Debug, Clone)]
pub struct Moving {
    pub info: CallInfo,
    /// The main meeting to return to; `None` on the way back to it.
    pub main: Option<CallInfo>,
}

/// Where a move goes from the meeting `here`; `main` is its main meeting, in a room.
pub fn moving(here: &CallInfo, main: Option<&CallInfo>, moved: calling::BreakoutMove) -> Moving {
    let main = main.unwrap_or(here).clone();
    if moved.returning {
        return Moving {
            info: CallInfo {
                meeting: Some(moved.target),
                video: false,
                people: Vec::new(),
                ..main
            },
            main: None,
        };
    }
    Moving {
        info: CallInfo {
            kind: CallKind::Meeting,
            title: moved.room_name,
            conversation_id: Some(moved.target.thread_id.clone()),
            people: Vec::new(),
            incoming: false,
            video: false,
            meeting: Some(moved.target),
            thread_root: None,
        },
        main: Some(main),
    }
}

impl CallInfo {
    /// The title the windows show; a meeting without a chat title is "Meeting" in your language.
    pub fn shown_title(&self) -> String {
        if self.title.is_empty() {
            meeting::meeting_title()
        } else {
            self.title.clone()
        }
    }

    /// The title sent to Teams, which everyone in the meeting sees: not translated.
    pub fn sent_title(&self) -> String {
        if self.title.is_empty() {
            meeting::UNTITLED.to_owned()
        } else {
            self.title.clone()
        }
    }

    /// A meeting known only by its address.
    pub fn of_meeting(target: calling::MeetingTarget) -> CallInfo {
        CallInfo {
            kind: CallKind::Meeting,
            title: String::new(),
            conversation_id: Some(target.thread_id.clone()),
            people: Vec::new(),
            incoming: false,
            video: false,
            meeting: Some(target),
            thread_root: None,
        }
    }

    pub fn test() -> CallInfo {
        CallInfo {
            kind: CallKind::Test,
            title: test_call_title(),
            conversation_id: None,
            people: vec![Person {
                mri: ECHO_MRI.to_owned(),
                name: echo_name(),
            }],
            incoming: false,
            video: false,
            meeting: None,
            thread_root: None,
        }
    }

    pub fn incoming(ring: &calling::IncomingRing) -> CallInfo {
        let caller = Person {
            mri: ring.caller.mri.clone(),
            name: ring.caller.display_name.clone(),
        };
        CallInfo {
            kind: if ring.is_group {
                CallKind::Group
            } else {
                CallKind::Direct
            },
            title: ring
                .subject
                .clone()
                .filter(|subject| !subject.trim().is_empty())
                .unwrap_or_else(|| caller.name.clone()),
            conversation_id: ring.thread_id.clone(),
            people: vec![caller],
            incoming: true,
            video: false,
            meeting: None,
            thread_root: None,
        }
    }

    /// A group chat's room, opened without ringing anyone (Rusty Teams' `group_room`).
    pub fn is_group_room(&self) -> bool {
        self.kind == CallKind::Group && !self.incoming && self.people.is_empty()
    }

    /// The room of this call's chat: the engine asks Teams to ring nobody when nobody is named.
    fn into_group_room(self) -> CallInfo {
        CallInfo {
            people: Vec::new(),
            incoming: false,
            ..self
        }
    }

    pub fn spec(&self) -> CallSpec {
        match self.kind {
            CallKind::Test => CallSpec::Echo,
            CallKind::Direct | CallKind::Group => CallSpec::People {
                callees: self
                    .people
                    .iter()
                    .map(|person| Callee {
                        mri: person.mri.clone(),
                        display_name: person.name.clone(),
                    })
                    .collect(),
                thread_id: self.conversation_id.clone().unwrap_or_default(),
            },
            CallKind::Meeting => match &self.meeting {
                Some(target) => CallSpec::Meeting(target.clone()),
                // Never built without a target; the echo call is harmless if it ever is.
                None => CallSpec::Echo,
            },
        }
    }
}

/// Someone a call can go to: the people of your 1:1 chats, as Rusty Teams offers them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferCandidate {
    pub person: Person,
    pub chat_id: String,
}

/// Transfer targets from the chats, without the person already in the call and the Echo bot.
pub fn transfer_candidates(
    chats: &[ChatRecord],
    me: Option<&str>,
    peer: Option<&str>,
) -> Vec<TransferCandidate> {
    chats
        .iter()
        .filter(|chat| is_one_on_one(chat) && !is_echo_chat(chat))
        .filter_map(|chat| {
            let info = plan_for_chat(chat, me).filter(|info| info.kind == CallKind::Direct)?;
            let person = info.people.into_iter().next()?;
            (Some(person.mri.as_str()) != peer).then(|| TransferCandidate {
                person,
                chat_id: chat.id.clone(),
            })
        })
        .collect()
}

/// The call that consults the transfer target, beside the held call.
pub fn consult_info(candidate: &TransferCandidate) -> CallInfo {
    CallInfo {
        kind: CallKind::Direct,
        title: candidate.person.name.clone(),
        conversation_id: Some(candidate.chat_id.clone()),
        people: vec![candidate.person.clone()],
        incoming: false,
        video: false,
        meeting: None,
        thread_root: None,
    }
}

fn is_one_on_one(chat: &ChatRecord) -> bool {
    chat.kind.eq_ignore_ascii_case(ONE_ON_ONE_KIND)
}

/// Teams starts the Echo test call from the Echo chat's call button.
pub fn is_echo_chat(chat: &ChatRecord) -> bool {
    let bare = ECHO_MRI.trim_start_matches("28:");
    is_one_on_one(chat)
        && (chat.id.contains(bare)
            || chat.members.iter().any(|member| {
                member
                    .user_id
                    .as_deref()
                    .is_some_and(|id| id == ECHO_MRI || id == bare)
            }))
}

/// The call a chat's call button places, like Teams: 1:1 and group chats with people in them.
/// `None` for meeting chats, self chats and chats with only bots.
pub fn plan_for_chat(chat: &ChatRecord, me: Option<&str>) -> Option<CallInfo> {
    if chat.id.starts_with(NOTES_PREFIX) {
        return None;
    }
    if is_echo_chat(chat) {
        return Some(CallInfo {
            conversation_id: Some(chat.id.clone()),
            ..CallInfo::test()
        });
    }
    let group = has_group_room(chat, me);
    if !group && !is_one_on_one(chat) {
        return None;
    }
    let people = others(chat, me);
    let title = match people.as_slice() {
        [] => return None,
        [person] if !group => person.name.clone(),
        _ => chat.display_title(),
    };
    Some(CallInfo {
        kind: if group {
            CallKind::Group
        } else {
            CallKind::Direct
        },
        title,
        conversation_id: Some(chat.id.clone()),
        people,
        incoming: false,
        video: false,
        meeting: None,
        thread_root: None,
    })
}

/// The people in the chat a call can ring.
fn others(chat: &ChatRecord, me: Option<&str>) -> Vec<Person> {
    let members = chat.members.iter().filter(|member| !member.is_bot());
    members
        .filter_map(|member| {
            let user_id = member.user_id.as_deref()?;
            (Some(user_id) != me).then(|| Person {
                mri: user_mri(user_id),
                name: member.display_name.clone(),
            })
        })
        .collect()
}

/// Whether the chat is a group's, with a room of its own that Meet Now opens. It invites nobody,
/// so a group without anyone else to call has one too. A chat stored as 1:1 with several other
/// people is a group as well: its phone button rings them all.
pub fn has_group_room(chat: &ChatRecord, me: Option<&str>) -> bool {
    if chat.id.starts_with(NOTES_PREFIX) || is_echo_chat(chat) {
        return false;
    }
    // Before the account is known you count as one of the others.
    let direct = if me.is_some() { 1 } else { 2 };
    chat.kind.eq_ignore_ascii_case(GROUP_KIND)
        || (is_one_on_one(chat) && others(chat, me).len() > direct)
}

/// Whether a call or meeting runs in a chat or channel.
#[derive(Debug, Clone, PartialEq)]
pub enum Running {
    No,
    Yes(calling::MeetingTarget),
    /// Teams named no organizer or tenant to join it by; a chat's own room leads there too.
    Unnamed,
}

impl Running {
    fn of(meeting: Option<calling::meeting::LiveMeeting>, now_unix: i64) -> Running {
        match meeting.filter(|meeting| meeting.is_running(now_unix)) {
            Some(meeting) => meeting.target().map_or(Running::Unnamed, Running::Yes),
            None => Running::No,
        }
    }
}

/// What starting or rejoining a chat's call leads to.
#[derive(Debug, Clone, PartialEq)]
pub enum Place {
    /// The call that runs in the chat, through the pre-join screen.
    Join(calling::MeetingTarget),
    Start(CallInfo),
}

/// Nobody answered whether a call runs. That is not "no call runs": ringing people who are in that
/// very call makes them "unavailable".
pub fn lookup_failed() -> String {
    gettext("Could not check whether a call is running here. Nobody was called.")
}

/// A group chat's call, once Teams said whether one runs there. Only the phone button rings the
/// group, and only when surely no call runs. `again`: a Rejoin, which never rings a group, also
/// not whoever rang you; without a running call it opens the chat's room. Meet Now rings nobody
/// either way, so it opens the room also when nothing is known.
pub fn place_group_call(
    info: CallInfo,
    again: bool,
    running: Result<Running, String>,
) -> Result<Place, String> {
    match running {
        Ok(Running::Yes(target)) => Ok(Place::Join(target)),
        Ok(Running::No) if !again => Ok(Place::Start(info)),
        Ok(Running::No | Running::Unnamed) => Ok(Place::Start(info.into_group_room())),
        Err(_) if !again && info.is_group_room() => Ok(Place::Start(info)),
        Err(notice) => Err(notice),
    }
}

/// The call one of a chat's two call buttons places, as Rusty Teams' `start_chat_call`: the
/// phone rings the chat's people, and so does the camera in a 1:1 chat, with yours on. In a
/// group chat the camera is Teams' Meet now: it opens the chat's room and rings nobody, the
/// others see the call in the chat and join it themselves. Your camera is then as you last joined
/// a meeting (`camera_on`).
pub fn chat_call(
    chat: &ChatRecord,
    me: Option<&str>,
    video: bool,
    camera_on: bool,
) -> Option<CallInfo> {
    if video && has_group_room(chat, me) {
        return Some(CallInfo {
            kind: CallKind::Group,
            title: chat.display_title(),
            conversation_id: Some(chat.id.clone()),
            people: Vec::new(),
            incoming: false,
            video: camera_on,
            meeting: None,
            thread_root: None,
        });
    }
    plan_for_chat(chat, me).map(|info| CallInfo { video, ..info })
}

pub fn load_device(store: &Store, key: &str) -> DeviceChoice {
    match store.meta(key).ok().flatten() {
        Some(value) if !value.is_empty() && value != DEFAULT_DEVICE => DeviceChoice::Device(value),
        _ => DeviceChoice::SystemDefault,
    }
}

pub fn save_device(store: &Store, key: &str, choice: &DeviceChoice) {
    let value = match choice {
        DeviceChoice::SystemDefault => DEFAULT_DEVICE,
        DeviceChoice::Device(value) => value,
    };
    if let Err(error) = store.set_meta(key, value) {
        log::warn!("could not save the {key} device: {error}");
    }
}

pub fn load_mic(store: &Store) -> MicSettings {
    store
        .meta(MIC_KEY)
        .ok()
        .flatten()
        .map(|text| parse_mic(&text))
        .unwrap_or_default()
}

pub fn save_mic(store: &Store, settings: MicSettings) {
    if let Err(error) = store.set_meta(MIC_KEY, &serialize_mic(settings)) {
        log::warn!("could not save the microphone settings: {error}");
    }
}

/// The Rusty Teams format, so both apps read the same setting.
fn serialize_mic(settings: MicSettings) -> String {
    format!(
        "noise={}\nnoise_mode={}\ngain={}\nmusic={}",
        if settings.noise_suppression {
            "on"
        } else {
            "off"
        },
        settings.noise_mode.key(),
        settings.auto_gain,
        settings.music_mode
    )
}

fn parse_mic(text: &str) -> MicSettings {
    let mut settings = MicSettings::default();
    for (key, value) in text.lines().filter_map(|line| line.split_once('=')) {
        match key {
            "noise" => match value {
                "on" | "auto" | "low" => settings.noise_suppression = true,
                "off" => settings.noise_suppression = false,
                _ => {}
            },
            "noise_mode" => settings.noise_mode = NoiseMode::from_key(value).unwrap_or_default(),
            "gain" => settings.auto_gain = value != "false",
            "music" => settings.music_mode = value == "true",
            _ => {}
        }
    }
    settings
}

/// Places and answers calls: the Teams call engine, or scripted calls in the demo.
#[derive(Clone)]
pub enum Calls {
    Live(Arc<launcher::Launcher>),
    Demo,
}

impl Calls {
    pub fn start(&self, info: &CallInfo) -> CallHandle {
        match self {
            Calls::Live(launcher) => launcher.start_call(info.spec(), info.video),
            Calls::Demo => demo::start(info.clone()),
        }
    }

    /// Answers a ring, with the camera on for `AcceptMode::Video`. `None` when the call is
    /// gone or the engine is not running.
    pub async fn accept(
        &self,
        ring_id: u64,
        info: CallInfo,
        mode: AcceptMode,
        beside: bool,
    ) -> Option<CallHandle> {
        match self {
            Calls::Live(launcher) => {
                let launcher = launcher.clone();
                crate::runtime::run(
                    async move { launcher.accept_ring(ring_id, mode, beside).await },
                )
                .await
                .flatten()
            }
            Calls::Demo => Some(demo::start(CallInfo {
                video: mode == AcceptMode::Video,
                ..info
            })),
        }
    }

    /// Waits until calls can be placed. The error is the notice to show, as below.
    pub async fn ready(&self) -> Result<(), String> {
        match self {
            Calls::Live(launcher) => {
                let launcher = launcher.clone();
                crate::runtime::run(async move { launcher.ready().await })
                    .await
                    .unwrap_or_else(|| Err(lookup_failed()))
            }
            Calls::Demo => Ok(()),
        }
    }

    /// Teams' live meeting of a meeting or group chat or a channel, running or not; none in the
    /// demo.
    pub async fn live_meeting(
        &self,
        thread_id: &str,
    ) -> Result<Option<calling::meeting::LiveMeeting>, String> {
        match self {
            Calls::Live(launcher) => {
                let (launcher, thread_id) = (launcher.clone(), thread_id.to_owned());
                crate::runtime::run(async move { launcher.live_meeting(&thread_id).await })
                    .await
                    .unwrap_or_else(|| Err(lookup_failed()))
            }
            Calls::Demo => Ok(None),
        }
    }

    /// The running meeting of a meeting chat or channel, or a group chat's running call.
    pub async fn running_meeting(&self, thread_id: &str) -> Result<Running, String> {
        match self {
            Calls::Live(_) => {
                let meeting = self.live_meeting(thread_id).await?;
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |since| since.as_secs() as i64);
                Ok(Running::of(meeting, now))
            }
            Calls::Demo => Ok(demo::running_meeting(thread_id).map_or(Running::No, Running::Yes)),
        }
    }

    /// Looks a meeting ID up with Teams. The error is the notice to show.
    pub async fn resolve_meeting(
        &self,
        code: &teams_core::MeetingCode,
    ) -> Result<calling::MeetingTarget, String> {
        let meeting_data = code.meeting_data();
        match self {
            Calls::Live(launcher) => {
                let launcher = launcher.clone();
                let resolved =
                    crate::runtime::run(
                        async move { launcher.resolve_meeting(meeting_data).await },
                    )
                    .await
                    .unwrap_or_else(|| Err(String::new()));
                resolved.map_err(|message| {
                    if message == launcher::not_ready() || message == launcher::sign_in_needed() {
                        message
                    } else {
                        meeting::not_found()
                    }
                })
            }
            Calls::Demo => Ok(demo::meeting_target(Some(meeting_data))),
        }
    }

    /// A call beside the held one, to talk to the transfer target first.
    pub fn start_consult(&self, info: &CallInfo) -> CallHandle {
        match self {
            Calls::Live(launcher) => launcher.start_consult(info.spec()),
            Calls::Demo => demo::start(info.clone()),
        }
    }

    pub fn set_default_camera(&self, camera: DeviceChoice) {
        if let Calls::Live(launcher) = self {
            launcher.set_default_camera(camera);
        }
    }

    /// Microsoft refused the call engine's session and Teams web asks for the sign-in, so the
    /// sign-in window helps (Rusty Teams' `teams_asks_for_sign_in`).
    pub fn teams_asks_for_sign_in(&self) -> bool {
        match self {
            Calls::Live(launcher) => launcher.teams_asks_for_sign_in(),
            Calls::Demo => false,
        }
    }

    /// The cameras, as the call engine sees them.
    pub async fn cameras(&self) -> Vec<calling::CameraDevice> {
        match self {
            Calls::Live(_) => crate::runtime::run_blocking(calling::camera::list_cameras)
                .await
                .unwrap_or_default(),
            Calls::Demo => demo::cameras(),
        }
    }

    /// The Decline button: Teams stops ringing on all of the user's devices.
    pub fn decline(&self, ring_id: u64) {
        if let Calls::Live(launcher) = self {
            launcher.decline_ring(ring_id);
        }
    }

    pub fn set_default_mic(&self, settings: MicSettings) {
        if let Calls::Live(launcher) = self {
            launcher.set_default_mic(settings);
        }
    }

    /// Microphones and speakers, as the call engine sees them.
    pub async fn devices(&self) -> DeviceLists {
        match self {
            Calls::Live(_) => crate::runtime::run_blocking(|| {
                calling::devices::list_devices(&calling::devices::shared_factory())
            })
            .await
            .unwrap_or_default(),
            Calls::Demo => demo::devices(),
        }
    }

    /// Microsoft's background pictures; the demo has its own made-up ones.
    pub async fn refresh_backgrounds(
        &self,
        cache: calling::BackgroundCache,
    ) -> Option<Vec<calling::DefaultBackground>> {
        let Calls::Live(launcher) = self else {
            return None;
        };
        let launcher = launcher.clone();
        crate::runtime::run(async move {
            launcher
                .refresh_backgrounds(&cache, effects::SHOWN_IMAGES)
                .await
        })
        .await
        .flatten()
    }

    pub async fn download_background(
        &self,
        cache: calling::BackgroundCache,
        image: calling::DefaultBackground,
    ) -> Option<std::path::PathBuf> {
        let Calls::Live(launcher) = self else {
            return None;
        };
        let launcher = launcher.clone();
        crate::runtime::run(async move { launcher.download_background(&cache, &image).await })
            .await
            .flatten()
    }
}

/// A device entry's label: the call engine names its default entries in English.
pub fn device_label(label: &str) -> String {
    match label {
        calling::devices::DEFAULT_DEVICE_LABEL => gettext("Default device"),
        calling::camera::DEFAULT_CAMERA_LABEL => gettext("Default camera"),
        other => other.to_owned(),
    }
}

/// `calling::ShareSource::label`, translated: a screen or window without a title gets a name.
pub fn share_label(source: &calling::ShareSource) -> String {
    match (source.kind, source.title.trim()) {
        (calling::ShareKind::Screen, "") => gettext("Entire screen"),
        (_, "") => gettext("Window"),
        (_, title) => title.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use store::MemberRecord;

    #[test]
    fn a_room_remembers_its_main_meeting_and_a_second_room_too() {
        let target = |thread: &str| calling::MeetingTarget {
            thread_id: thread.to_owned(),
            ..demo::meeting_target(None)
        };
        let moved = |room: &str, thread: &str, returning| calling::BreakoutMove {
            room_name: room.to_owned(),
            target: target(thread),
            returning,
        };
        let planning = CallInfo {
            kind: CallKind::Meeting,
            title: "Planning".into(),
            meeting: Some(target("main")),
            video: true,
            ..CallInfo::test()
        };
        let first = moving(&planning, None, moved("Room 1", "one", false));
        assert_eq!(first.info.title, "Room 1");
        assert_eq!(first.info.meeting, Some(target("one")));
        assert!(!first.info.video);
        let second = moving(
            &first.info,
            first.main.as_ref(),
            moved("Room 2", "two", false),
        );
        assert_eq!(second.main.as_ref().unwrap().title, "Planning");
        let back = moving(&second.info, second.main.as_ref(), moved("", "main", true));
        assert_eq!(back.info.title, "Planning");
        assert_eq!(back.info.meeting, Some(target("main")));
        assert!(back.main.is_none());
    }

    #[test]
    fn a_meeting_without_a_title_shows_and_sends_meeting() {
        let mut info = CallInfo::test();
        info.title = String::new();
        assert_eq!(info.shown_title(), "Meeting");
        assert_eq!(info.sent_title(), "Meeting");
        info.title = "Weekly sync".to_owned();
        assert_eq!(info.shown_title(), "Weekly sync");
        assert_eq!(info.sent_title(), "Weekly sync");
    }

    #[test]
    fn untranslated_engine_labels_are_the_engines() {
        for label in [
            calling::devices::DEFAULT_DEVICE_LABEL,
            calling::camera::DEFAULT_CAMERA_LABEL,
            "USB Audio",
        ] {
            assert_eq!(device_label(label), label);
        }
        for (kind, title) in [
            (calling::ShareKind::Screen, ""),
            (calling::ShareKind::Window, " "),
            (calling::ShareKind::Window, "Notes"),
        ] {
            let source = calling::ShareSource {
                id: 1,
                kind,
                title: title.to_owned(),
            };
            assert_eq!(share_label(&source), source.label());
        }
    }

    fn member(id: &str, name: &str) -> MemberRecord {
        MemberRecord {
            user_id: Some(id.to_owned()),
            display_name: name.to_owned(),
        }
    }

    fn chat(id: &str, kind: &str, members: Vec<MemberRecord>) -> ChatRecord {
        ChatRecord {
            id: id.to_owned(),
            kind: kind.to_owned(),
            title: String::new(),
            member_summary: "Ana, Ben".to_owned(),
            members,
            ..ChatRecord::default()
        }
    }

    #[test]
    fn a_one_on_one_chat_calls_the_other_person() {
        let chat = chat(
            "19:a_b@unq.gbl.spaces",
            "oneOnOne",
            vec![member("me", "Me"), member("ana", "Ana")],
        );
        let plan = plan_for_chat(&chat, Some("me")).expect("callable");
        assert_eq!(plan.kind, CallKind::Direct);
        assert_eq!(plan.title, "Ana");
        assert_eq!(
            plan.people,
            vec![Person {
                mri: "8:orgid:ana".to_owned(),
                name: "Ana".to_owned()
            }]
        );
        let CallSpec::People { callees, thread_id } = plan.spec() else {
            panic!("a people call");
        };
        assert_eq!(
            callees,
            vec![Callee {
                mri: "8:orgid:ana".to_owned(),
                display_name: "Ana".to_owned()
            }]
        );
        assert_eq!(thread_id, "19:a_b@unq.gbl.spaces");
    }

    #[test]
    fn a_one_on_one_chat_with_several_others_is_a_group() {
        let several = chat(
            "g",
            "oneOnOne",
            vec![
                member("me", "Me"),
                member("ana", "Ana"),
                member("ben", "Ben"),
            ],
        );
        assert!(has_group_room(&several, Some("me")));
        // The phone asks first whether a call runs, and Meet Now and Rejoin ring nobody.
        let phone = chat_call(&several, Some("me"), false, false).expect("callable");
        assert_eq!(phone.kind, CallKind::Group);
        assert_eq!(phone.title, "Ana, Ben");
        let failed = place_group_call(phone.clone(), false, Err("no answer".into()));
        assert_eq!(rung(&failed), None);
        let rejoined = place_group_call(phone, true, Ok(Running::No));
        assert_eq!(rung(&rejoined), Some(Vec::new()));
        let meet_now = chat_call(&several, Some("me"), true, false).expect("a room");
        assert!(meet_now.is_group_room());
        // It is nobody's own chat to write or transfer to.
        assert!(transfer_candidates(std::slice::from_ref(&several), Some("me"), None).is_empty());

        // Before the account is known, a 1:1 chat has two people and stays one.
        let ana = chat(
            "a",
            "oneOnOne",
            vec![member("me", "Me"), member("ana", "Ana")],
        );
        assert!(!has_group_room(&ana, None) && !has_group_room(&ana, Some("me")));
        assert!(has_group_room(&several, None));
    }

    #[test]
    fn a_group_chat_calls_everyone_but_me_and_bots() {
        let chat = chat(
            "19:group@thread.v2",
            "group",
            vec![
                member("me", "Me"),
                member("ana", "Ana"),
                member("28:bot", "Bot"),
                member("ben", "Ben"),
            ],
        );
        let plan = plan_for_chat(&chat, Some("me")).expect("callable");
        assert_eq!(plan.kind, CallKind::Group);
        assert_eq!(plan.title, "Ana, Ben");
        assert_eq!(plan.people.len(), 2);
    }

    /// Whom the placed call rings; `None` when it joins the running one or places nothing.
    fn rung(place: &Result<Place, String>) -> Option<Vec<String>> {
        match place {
            Ok(Place::Start(info)) => match info.spec() {
                CallSpec::People { callees, thread_id } => {
                    assert_eq!(thread_id, "g");
                    Some(callees.into_iter().map(|callee| callee.mri).collect())
                }
                spec => panic!("not a chat's call: {spec:?}"),
            },
            Ok(Place::Join(_)) | Err(_) => None,
        }
    }

    fn live_group_call(organizer: Option<&str>) -> calling::meeting::LiveMeeting {
        calling::meeting::LiveMeeting {
            subject: None,
            started_at: None,
            attendance: Default::default(),
            thread_id: "g".to_owned(),
            message_id: None,
            conversation_url: None,
            expiration: Some(2_000),
            organizer_id: organizer.map(str::to_owned),
            tenant_id: organizer.map(|_| "tenant".to_owned()),
            meeting_code: None,
            passcode: None,
        }
    }

    #[test]
    fn a_running_call_without_ids_is_still_a_running_call() {
        let named = Running::of(Some(live_group_call(Some("ana"))), 1_000);
        assert!(matches!(named, Running::Yes(target) if target.organizer_id == "ana"));
        assert_eq!(
            Running::of(Some(live_group_call(None)), 1_000),
            Running::Unnamed
        );
        assert_eq!(
            Running::of(Some(live_group_call(None)), 3_000),
            Running::No,
            "it has expired"
        );
        assert_eq!(Running::of(None, 1_000), Running::No);
    }

    #[test]
    fn only_the_phone_button_rings_a_group_and_only_without_a_running_call() {
        let group = chat(
            "g",
            "group",
            vec![member("me", "Me"), member("ana", "Ana"), member("bo", "Bo")],
        );
        let phone = || chat_call(&group, Some("me"), false, false).expect("callable");
        let meet_now = || chat_call(&group, Some("me"), true, false).expect("a room");
        let running = || Running::of(Some(live_group_call(Some("ana"))), 1_000);
        let everyone = vec!["8:orgid:ana".to_owned(), "8:orgid:bo".to_owned()];
        let nobody = Some(Vec::new());

        assert_eq!(
            rung(&place_group_call(phone(), false, Ok(Running::No))),
            Some(everyone)
        );
        for place in [
            place_group_call(phone(), false, Ok(running())),
            place_group_call(meet_now(), false, Ok(running())),
            place_group_call(phone(), true, Ok(running())),
        ] {
            assert!(matches!(place, Ok(Place::Join(_))));
        }
        assert_eq!(
            rung(&place_group_call(phone(), false, Ok(Running::Unnamed))),
            nobody
        );
        assert_eq!(
            place_group_call(phone(), false, Err("offline".to_owned())),
            Err("offline".to_owned())
        );
        for unknown in [Ok(Running::No), Ok(Running::Unnamed), Err(String::new())] {
            assert_eq!(rung(&place_group_call(meet_now(), false, unknown)), nobody);
        }
    }

    #[test]
    fn rejoining_a_group_call_rings_nobody_whoever_started_it() {
        let group = chat(
            "g",
            "group",
            vec![member("me", "Me"), member("ana", "Ana"), member("bo", "Bo")],
        );
        let placed = chat_call(&group, Some("me"), false, false).expect("callable");
        let room = chat_call(&group, Some("me"), true, false).expect("a room");
        let answered = CallInfo {
            incoming: true,
            people: vec![Person {
                mri: "8:orgid:ana".to_owned(),
                name: "Ana".to_owned(),
            }],
            ..placed.clone()
        };
        for info in [placed, room, answered] {
            for running in [Running::No, Running::Unnamed] {
                assert_eq!(
                    rung(&place_group_call(info.clone(), true, Ok(running))),
                    Some(Vec::new())
                );
            }
            let failed = place_group_call(info, true, Err("offline".to_owned()));
            assert_eq!(failed, Err("offline".to_owned()));
        }
    }

    #[test]
    fn meet_now_in_a_group_opens_its_room_and_rings_nobody() {
        let group = chat(
            "19:group@thread.v2",
            "group",
            vec![member("me", "Me"), member("ana", "Ana")],
        );
        for camera_on in [false, true] {
            let room = chat_call(&group, Some("me"), true, camera_on).expect("a room");
            assert!(room.is_group_room());
            assert_eq!(room.video, camera_on);
            let CallSpec::People { callees, thread_id } = room.spec() else {
                panic!("the chat's room");
            };
            assert!(callees.is_empty());
            assert_eq!(thread_id, "19:group@thread.v2");
        }
        // The phone still rings the members, with the camera off whatever was saved.
        let ring = chat_call(&group, Some("me"), false, true).expect("callable");
        assert!(!ring.is_group_room() && !ring.video);
        assert_eq!(ring.people.len(), 1);
        // Nobody else to ring: the room is there all the same.
        let alone = chat("19:alone@thread.v2", "group", vec![member("me", "Me")]);
        assert!(chat_call(&alone, Some("me"), true, false).is_some());
        assert_eq!(chat_call(&alone, Some("me"), false, false), None);
        // A video call in a 1:1 chat rings with the camera on; a meeting chat has Join.
        let ana = chat(
            "19:a_b@unq.gbl.spaces",
            "oneOnOne",
            vec![member("me", "Me"), member("ana", "Ana")],
        );
        let call = chat_call(&ana, Some("me"), true, false).expect("callable");
        assert!(call.video && call.kind == CallKind::Direct && call.people.len() == 1);
        let meeting = chat("19:meeting_x@thread.v2", "meeting", vec![]);
        assert!(!has_group_room(&meeting, Some("me")));
        assert_eq!(chat_call(&meeting, Some("me"), true, false), None);
    }

    #[test]
    fn meeting_chats_notes_and_bot_only_chats_are_not_callable() {
        let meeting = chat(
            "19:meeting_x@thread.v2",
            "meeting",
            vec![member("ana", "Ana")],
        );
        assert_eq!(plan_for_chat(&meeting, Some("me")), None);
        let notes = chat("48:notes", "oneOnOne", vec![member("me", "Me")]);
        assert_eq!(plan_for_chat(&notes, Some("me")), None);
        let bot = chat(
            "19:bot",
            "oneOnOne",
            vec![member("me", "Me"), member("28:other-bot", "Bot")],
        );
        assert_eq!(plan_for_chat(&bot, Some("me")), None);
    }

    #[test]
    fn the_echo_chat_starts_the_test_call() {
        let echo = chat(
            "19:echo",
            "oneOnOne",
            vec![member("me", "Me"), member(ECHO_MRI, "Echo")],
        );
        let plan = plan_for_chat(&echo, Some("me")).expect("callable");
        assert_eq!(plan.kind, CallKind::Test);
        assert!(matches!(plan.spec(), CallSpec::Echo));
    }

    #[test]
    fn mic_settings_round_trip_in_the_rusty_teams_format() {
        for auto_gain in [false, true] {
            for noise_suppression in [false, true] {
                for music_mode in [false, true] {
                    let settings = MicSettings {
                        auto_gain,
                        noise_suppression,
                        music_mode,
                        ..MicSettings::default()
                    };
                    assert_eq!(parse_mic(&serialize_mic(settings)), settings);
                }
            }
        }
        assert!(!parse_mic("noise=off\ngain=true").noise_suppression);
    }

    #[test]
    fn transfer_goes_to_the_people_of_one_on_one_chats_but_not_the_peer() {
        let chats = vec![
            chat(
                "a",
                "oneOnOne",
                vec![member("me", "Me"), member("ana", "Ana")],
            ),
            chat(
                "b",
                "oneOnOne",
                vec![member("me", "Me"), member("ben", "Ben")],
            ),
            chat(
                "g",
                "group",
                vec![member("me", "Me"), member("ana", "Ana"), member("cy", "Cy")],
            ),
        ];
        let candidates = transfer_candidates(&chats, Some("me"), Some("8:orgid:ana"));
        assert_eq!(
            candidates,
            vec![TransferCandidate {
                person: Person {
                    mri: "8:orgid:ben".to_owned(),
                    name: "Ben".to_owned(),
                },
                chat_id: "b".to_owned(),
            }]
        );
        let consult = consult_info(&candidates[0]);
        assert_eq!(consult.kind, CallKind::Direct);
        assert_eq!(consult.title, "Ben");
    }
}

#[cfg(test)]
mod device_probe {
    /// Lists this machine's audio devices as the call engine sees them. Opens no call.
    /// `cargo test -p conflux device_probe -- --ignored --nocapture`
    #[test]
    #[ignore = "needs a sound server"]
    fn list_audio_devices() {
        let lists = calling::devices::list_devices(&calling::devices::shared_factory());
        for device in lists.inputs.iter().chain(&lists.outputs) {
            println!(
                "{:>2} key={:?} name={:?}",
                device.index,
                device.key(),
                device.name
            );
        }
        println!(
            "{} inputs, {} outputs",
            lists.inputs.len(),
            lists.outputs.len()
        );
        for camera in calling::camera::list_cameras() {
            println!("camera key={:?} name={:?}", camera.key, camera.name);
        }
    }
}
