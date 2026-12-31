//! Scripted calls for `--demo`: they ring, connect, show made-up audio levels, test-pattern
//! video and someone talking, and answer mute, camera, sharing, hold, transfer, device switches,
//! live captions (what the person talking says, word by word), starting and stopping a recording
//! or transcription, turning incoming video off and on, and hangup like the engine does. Every
//! two seconds they measure a made-up network that turns poor for a while. The "Weekly sync" chat has a running meeting; a meeting
//! joined by its ID waits in the lobby first. Nothing leaves the machine; no microphone, camera
//! or screen is opened.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use calling::blur::BlurSettings;
use calling::captions::CaptionIdSource;
use calling::effects::EffectsThread;
use calling::health::QualityTracker;
use calling::video_frame::{VideoKey, VideoPicture, bgra_from_i420};
use calling::video_pattern::{PatternKind, pattern_frame};
use calling::{
    AudioDevice, BreakoutRoom, CallCommand, CallControl, CallHandle, CallHealth, CallState,
    CallUpdate, CameraDevice, CaptionEntry, CaptionState, DeviceChoice, DeviceLists, EndReason,
    HealthSample, HoldState, Limitation, MediaPath, MeetingRole, MeetingRooms, MeetingTarget,
    MuteCommand, Progress, PublishedState, Reaction, RecordingKind, RoomsRequest, RosterEntry,
    ShareKind, ShareSource, StopScope, TransportDetails, call_channel,
};

use super::effects::BackgroundApplier;
use super::{CallInfo, CallKind, Person};

pub const OWN_MRI: &str = "8:orgid:demo-me";
const RING_START: Duration = Duration::from_millis(900);
const ANSWER_DELAY: Duration = Duration::from_millis(3200);
const CONNECT_DELAY: Duration = Duration::from_millis(1200);
const TICK: Duration = Duration::from_millis(100);
const TICKS_PER_SECOND: u32 = 10;
/// A network measurement every this many ticks: the engine's two seconds
/// (`calling::diagnostics::STATS_SAMPLE_SECONDS`).
const HEALTH_EVERY_TICKS: u32 = 2 * TICKS_PER_SECOND;
/// The made-up network is poor from the first to the second of these seconds in every cycle, so
/// the header's bars and the unstable network banner can be seen.
const POOR_NETWORK_SECONDS: (u32, u32) = (10, 30);
const NETWORK_CYCLE_SECONDS: u32 = 120;
/// While your camera is on, the computer holds the video back from 40 to 70 seconds into every
/// cycle: the overloaded-computer banner shows when a background is on.
const BUSY_CPU_SECONDS: (u32, u32) = (40, 70);
/// Ticks one person keeps talking before the next one (or a pause) follows.
const TURN_TICKS: u32 = 28;
/// In a group call the second person starts sharing a screen after this many ticks.
const SHARE_AFTER_TICKS: u32 = 60;
/// In meetings the second person shares from 10 to 45 seconds in, as in Rusty Teams' demo
/// (`SHARE_START`, `SHARE_END`), so zooming, popping out and the share ending can be tried.
const MEETING_SHARE_TICKS: (u32, u32) = (100, 450);
/// In a demo meeting the first person shares a whiteboard from 5 to 60 seconds in; the screen
/// share takes the stage while it runs.
const WHITEBOARD_TICKS: (u32, u32) = (50, 600);
const DEMO_WHITEBOARD_URL: &str = "https://example.com/whiteboard/weekly-sync";
/// What More › Whiteboard opens when nobody shares one.
const NEW_WHITEBOARD_URL: &str = "https://example.com/whiteboard/new";
const SCREEN_EVERY_TICKS: u32 = 3;
/// Spreads the test patterns of different people apart.
const PHASE: u32 = 97;
/// The demo meeting chat whose meeting is running.
const RUNNING_MEETING: &str = "demo-chat-sync";
/// The demo group chat where a call runs, with its two other members in it.
const RUNNING_GROUP_CALL: &str = "demo-chat-lunch";
const GROUP_CALL_GUESTS: [&str; 2] = ["demo-mei", "demo-tomas"];
const MEETING_THREAD: &str = "19:meeting_demo@thread.v2";
/// Platform Team › General, where the "Sprint review" meeting runs in a post's thread.
const CHANNEL_MEETING: &str = "19:demo-platform-general@thread.tacv2";
/// The channel meeting's post (Platform Team › General, "Sprint review"): Teams names it in
/// the running meeting (`MeetingTarget::message_id`), so the call's chat is its thread.
pub const CHANNEL_MEETING_POST: &str = "17650000000000001";
/// How long a meeting joined by its ID keeps you in the lobby.
const LOBBY_WAIT: Duration = Duration::from_millis(4500);
/// In meetings and group calls someone reacts after this, and the next person raises their hand.
const REACTION_AFTER_TICKS: u32 = 30;
const HAND_AFTER_TICKS: u32 = 45;
/// In meetings, these people knock at the lobby one after the other.
const LOBBY_GUESTS: [(&str, &str, u32); 2] = [
    ("8:orgid:demo-ana", "Ana Costa", 70),
    ("8:orgid:demo-lukas", "Lukas Brandt", 95),
];
/// Live captions come on this many ticks after they are asked for (the engine's captions bot
/// joins first).
const CAPTIONS_START_TICKS: u32 = 12;
/// A recording or transcription runs this many ticks after it is asked for (the engine's recorder
/// bot joins first; meanwhile the menu says it is starting).
const RECORDING_START_TICKS: u32 = 30;
/// A partial caption result every this many ticks, with this many more words, then the final one.
const CAPTION_EVERY_TICKS: u32 = 3;
const CAPTION_WORDS: usize = 2;
/// What the person talking says, one sentence per turn (the first two are Rusty Teams' demo).
const CAPTION_SENTENCES: [&str; 7] = [
    "Thanks everyone for joining, let us start with the release status.",
    "The build is green and the new call controls are ready for review.",
    "I still have two open issues on the calendar view.",
    "Can we move the design review to Thursday afternoon?",
    "I will share the numbers in the chat after the meeting.",
    "Sounds good, let us take the rest offline.",
    "One more thing, the captions now work in the GNOME app too.",
];
const GUESTS: [(&str, &str); 4] = [
    ("demo-jonas", "Jonas Weber"),
    ("demo-mei", "Mei Lin"),
    ("demo-tomas", "Tomás Ortega"),
    ("demo-priya", "Priya Natarajan"),
];

fn device(index: u16, key: &str, name: &str) -> AudioDevice {
    AudioDevice {
        index,
        guid: key.to_owned(),
        name: name.to_owned(),
    }
}

/// Upstream's demo devices.
pub fn devices() -> DeviceLists {
    DeviceLists {
        inputs: vec![
            device(0, "demo-headset-mic", "Headset Microphone"),
            device(1, "demo-builtin-mic", "Built-in Microphone"),
        ],
        outputs: vec![
            device(0, "demo-headset", "Headset"),
            device(1, "demo-speakers", "Speakers"),
        ],
    }
}

pub fn cameras() -> Vec<CameraDevice> {
    vec![
        CameraDevice {
            key: "demo-integrated-camera".to_owned(),
            name: "Integrated Camera".to_owned(),
            dshow_alias: None,
        },
        CameraDevice {
            key: "demo-usb-camera".to_owned(),
            name: "USB Camera".to_owned(),
            dshow_alias: None,
        },
    ]
}

/// The screens and windows the demo offers where the share menu lists them itself (X11).
fn share_sources() -> Vec<ShareSource> {
    vec![
        ShareSource {
            id: 1,
            kind: ShareKind::Screen,
            title: String::new(),
        },
        ShareSource {
            id: 2,
            kind: ShareKind::Window,
            title: "Release notes - Text Editor".to_owned(),
        },
    ]
}

pub fn running_meeting(thread_id: &str) -> Option<calling::MeetingTarget> {
    matches!(
        thread_id,
        RUNNING_MEETING | RUNNING_GROUP_CALL | CHANNEL_MEETING
    )
    .then(|| calling::MeetingTarget {
        thread_id: thread_id.to_owned(),
        message_id: (thread_id == CHANNEL_MEETING).then(|| CHANNEL_MEETING_POST.to_owned()),
        ..meeting_target(None)
    })
}

/// The meeting a demo meeting ID or link leads to.
pub fn meeting_target(meeting_data: Option<serde_json::Value>) -> calling::MeetingTarget {
    calling::MeetingTarget {
        thread_id: MEETING_THREAD.to_owned(),
        message_id: None,
        tenant_id: "demo-tenant".to_owned(),
        organizer_id: "demo-jonas".to_owned(),
        meeting_data,
    }
}

/// A breakout room of the demo meeting.
pub fn room_target() -> calling::MeetingTarget {
    calling::MeetingTarget {
        thread_id: "19:meeting_demo-room@thread.v2".to_owned(),
        ..meeting_target(None)
    }
}

/// The people already in a demo meeting.
fn with_guests(mut info: CallInfo) -> CallInfo {
    if info.kind == CallKind::Meeting && info.people.is_empty() {
        let group_call = info.conversation_id.as_deref() == Some(RUNNING_GROUP_CALL);
        info.people = GUESTS
            .iter()
            .filter(|(id, _)| !group_call || GROUP_CALL_GUESTS.contains(id))
            .map(|(id, name)| Person {
                mri: super::user_mri(id),
                name: (*name).to_owned(),
            })
            .collect();
    }
    info
}

/// Priya from the demo chats calls, with video.
pub fn ring() -> calling::IncomingRing {
    calling::IncomingRing {
        ring_id: 9_000_001,
        caller: calling::Caller {
            mri: super::user_mri("demo-priya"),
            display_name: "Priya Natarajan".to_owned(),
        },
        thread_id: Some("demo-chat-priya".to_owned()),
        message_id: None,
        video: true,
        is_group: false,
        subject: None,
        call_type: chatsvc::sounds::RingtoneCallType::Regular,
    }
}

pub fn start(info: CallInfo) -> CallHandle {
    let (handle, control) = call_channel();
    crate::runtime::spawn(run(control, with_guests(info)));
    handle
}

/// Who has a camera on: the other person in a 1:1 call, every third person in a group.
fn has_video(info: &CallInfo, index: usize) -> bool {
    match info.kind {
        CallKind::Test => false,
        CallKind::Direct => true,
        CallKind::Group | CallKind::Meeting => index.is_multiple_of(3),
    }
}

fn roster(info: &CallInfo, sharer: Option<&str>) -> Vec<RosterEntry> {
    // You started the demo meeting: organizers admit, mute and remove people.
    let me = RosterEntry {
        mri: OWN_MRI.to_owned(),
        display_name: "Sam Sample".to_owned(),
        role: (info.kind == CallKind::Meeting).then_some(MeetingRole::Organizer),
        ..RosterEntry::default()
    };
    std::iter::once(me)
        .chain(
            info.people
                .iter()
                .enumerate()
                .map(|(index, person)| RosterEntry {
                    mri: person.mri.clone(),
                    display_name: person.name.clone(),
                    // Some people in a group call sit muted, as they do.
                    muted: index % 3 == 2,
                    has_video: has_video(info, index),
                    sharing: sharer == Some(person.mri.as_str()),
                    ..RosterEntry::default()
                }),
        )
        .collect()
}

/// The raised hands (mri, rank) on the roster.
fn with_hands(mut entries: Vec<RosterEntry>, hands: &[(String, u64)]) -> Vec<RosterEntry> {
    for entry in &mut entries {
        entry.hand = hands
            .iter()
            .find(|(mri, _)| *mri == entry.mri)
            .map(|(_, rank)| PublishedState {
                state_id: format!("demo-hand-{rank}"),
                rank: *rank,
            });
    }
    entries
}

/// What the organizer did to the demo call's people: muted and removed, by mri.
#[derive(Default)]
struct Moderated {
    muted: HashSet<String>,
    removed: HashSet<String>,
}

/// Everyone: the call's people, with their hands, then the guests (in the lobby or let in).
fn scene(
    info: &CallInfo,
    sharer: Option<&str>,
    hands: &[(String, u64)],
    guests: &[RosterEntry],
    moderated: &Moderated,
) -> Vec<RosterEntry> {
    let mut entries = roster(info, sharer);
    entries.retain(|entry| !moderated.removed.contains(&entry.mri));
    for entry in &mut entries {
        entry.muted |= moderated.muted.contains(&entry.mri);
    }
    entries.extend(guests.iter().cloned());
    with_hands(entries, hands)
}

/// The caption result to send at `tick` while `speaker` has the turn: the turn's sentence grows
/// by a few words every few ticks, partial until the last word. Nothing between updates and
/// once the sentence is out.
fn demo_caption(tick: u32, speaker: &Person) -> Option<CaptionEntry> {
    let turn = tick / TURN_TICKS;
    let within = tick % TURN_TICKS;
    if !within.is_multiple_of(CAPTION_EVERY_TICKS) {
        return None;
    }
    let sentence = CAPTION_SENTENCES[turn as usize % CAPTION_SENTENCES.len()];
    let words: Vec<&str> = sentence.split(' ').collect();
    let step = (within / CAPTION_EVERY_TICKS) as usize;
    if step * CAPTION_WORDS >= words.len() {
        return None;
    }
    let shown = ((step + 1) * CAPTION_WORDS).min(words.len());
    Some(CaptionEntry {
        id: format!("demo-caption-{turn}"),
        id_source: CaptionIdSource::Utterance,
        user_id: speaker.mri.clone(),
        display_name: speaker.name.clone(),
        text: words[..shown].join(" "),
        is_final: Some(shown == words.len()),
    })
}

fn end(control: &CallControl, reason: EndReason) {
    control.send(CallUpdate::State(CallState::Ended { reason }));
}

async fn ring_out(control: &mut CallControl, info: &CallInfo) -> bool {
    let steps: Vec<(Option<Progress>, Duration)> = match info.kind {
        CallKind::Direct | CallKind::Group if !info.incoming && !info.is_group_room() => vec![
            (Some(Progress::Calling), RING_START),
            (Some(Progress::Ringing), ANSWER_DELAY),
        ],
        _ => vec![(None, CONNECT_DELAY)],
    };
    for (progress, wait) in steps {
        if let Some(progress) = progress {
            control.send(CallUpdate::Progress(progress));
        }
        if control
            .until_hangup(tokio::time::sleep(wait))
            .await
            .is_err()
        {
            return false;
        }
    }
    true
}

/// A smooth made-up speech level, 0 to about 0.3, as WebRTC's `audioLevel`.
fn speech(tick: u32, seed: f32) -> f32 {
    let t = tick as f32 * 0.1 + seed;
    let syllables = ((t * 7.3).sin() * (t * 3.1).sin()).abs();
    let words = ((t * 0.9).sin() * 0.5 + 0.5).powf(0.6);
    0.004 + 0.3 * syllables * words
}

struct Video {
    camera: bool,
    /// You see the others' video (`CallCommand::SetIncomingVideo`).
    incoming: bool,
    wanted: HashSet<String>,
    sharer: Option<String>,
    /// Your background and effects (`SetBackground`, `SetCameraEffects`), on the test pattern
    /// as the engine runs them on the camera: on a thread of their own, only while some are on
    /// and the camera is.
    blur: Arc<BlurSettings>,
    applier: BackgroundApplier,
    effects: Option<EffectsThread>,
}

/// Your own picture as the self view shows it: mirrored when "Mirror my video" is on.
fn self_view(mut picture: VideoPicture, blur: &BlurSettings) -> VideoPicture {
    if blur.effects().mirror {
        picture.flip_horizontally();
    }
    picture
}

fn publish_video(control: &CallControl, info: &CallInfo, video: &mut Video, tick: u32) {
    if !video.camera || !video.blur.active() {
        video.effects = None;
    }
    if video.camera {
        let frame = pattern_frame(PatternKind::Camera, tick * 3);
        if video.blur.active() {
            if video.effects.is_none() {
                let (hub, blur) = (control.video.clone(), video.blur.clone());
                video.effects = EffectsThread::spawn(video.blur.clone(), move |frame| {
                    hub.publish(
                        VideoKey::LocalCamera,
                        self_view(bgra_from_i420(frame), &blur),
                    );
                })
                .ok();
            }
            if let Some(effects) = &video.effects {
                effects.submit(frame);
            }
        } else {
            control.video.publish(
                VideoKey::LocalCamera,
                self_view(bgra_from_i420(frame), &video.blur),
            );
        }
    }
    for (index, person) in info.people.iter().enumerate() {
        if video.incoming && has_video(info, index) && video.wanted.contains(&person.mri) {
            let frame = pattern_frame(PatternKind::Camera, tick * 3 + (index as u32 + 1) * PHASE);
            control
                .video
                .publish(VideoKey::Person(person.mri.clone()), bgra_from_i420(frame));
        }
    }
    if video.sharer.is_some() && tick.is_multiple_of(SCREEN_EVERY_TICKS) {
        let frame = pattern_frame(PatternKind::Screen, tick);
        control
            .video
            .publish(VideoKey::Screen, bgra_from_i420(frame));
    }
}

/// Made-up network figures `second`s into the call, wobbling a little: poor for a while in every
/// cycle (Rusty Teams' demo figures for a poor network), your camera and the others' video
/// costing bandwidth.
fn demo_health_sample(second: u32, camera: bool, incoming: bool) -> HealthSample {
    let wobble = |speed: f64, seed: f64| (f64::from(second) * speed + seed).sin();
    let sent = if camera {
        1450. + 150. * wobble(0.7, 0.3)
    } else {
        38. + 4. * wobble(0.9, 0.1)
    };
    let received = if incoming {
        2100. + 300. * wobble(0.5, 1.1)
    } else {
        45. + 5. * wobble(0.8, 2.)
    };
    // What is left of the sent rate without the voice.
    let video_sent = if camera { (sent - 40.).max(0.) } else { 0. };
    let within = second % NETWORK_CYCLE_SECONDS;
    if (POOR_NETWORK_SECONDS.0..POOR_NETWORK_SECONDS.1).contains(&within) {
        HealthSample {
            loss_percent: 7.2 + 1.2 * wobble(1.3, 0.5),
            round_trip_ms: 340. + 30. * wobble(0.9, 1.7),
            jitter_ms: 38. + 4. * wobble(1.1, 0.9),
            sent_kbps: sent * 0.6,
            received_kbps: received * 0.55,
            video_sent_kbps: video_sent * 0.6,
            video_fps: if camera { 12. } else { 0. },
            video_width: if camera { 640 } else { 0 },
            video_height: if camera { 360 } else { 0 },
            limitation: Limitation::Bandwidth,
        }
    } else {
        let busy = camera && (BUSY_CPU_SECONDS.0..BUSY_CPU_SECONDS.1).contains(&within);
        HealthSample {
            loss_percent: 0.3 + 0.3 * wobble(1.3, 0.5),
            round_trip_ms: 46. + 8. * wobble(0.9, 1.7),
            jitter_ms: 6. + 2. * wobble(1.1, 0.9),
            sent_kbps: sent,
            received_kbps: received,
            video_sent_kbps: video_sent,
            video_fps: if camera { 30. } else { 0. },
            video_width: if camera { 1280 } else { 0 },
            video_height: if camera { 720 } else { 0 },
            limitation: if busy {
                Limitation::Cpu
            } else {
                Limitation::None
            },
        }
    }
}

/// A measurement as the engine sends it: the level from the engine's own rules.
fn demo_health(tracker: &mut QualityTracker, info: &CallInfo, sample: HealthSample) -> CallHealth {
    let quality = tracker.observe(Instant::now(), &sample);
    CallHealth {
        level: quality.level,
        cpu_limited: quality.cpu_limited,
        sample,
        transport: TransportDetails {
            dtls_state: "Connected".to_owned(),
            srtp_cipher: "AEAD_AES_128_GCM".to_owned(),
            ..TransportDetails::default()
        },
        path: if info.kind == CallKind::Direct {
            MediaPath::Direct
        } else {
            MediaPath::Mixer
        },
    }
}

/// What the service would do with the rooms.
fn change_rooms(meeting: &mut MeetingRooms, request: RoomsRequest) {
    let rooms = &mut meeting.rooms;
    let room = |name: String| {
        let target = MeetingTarget {
            thread_id: format!("19:meeting_{name}@thread.v2"),
            message_id: None,
            tenant_id: "demo".into(),
            organizer_id: "demo".into(),
            meeting_data: None,
        };
        BreakoutRoom::new(name, target)
    };
    match request {
        RoomsRequest::Load | RoomsRequest::Announce { .. } => {}
        RoomsRequest::Open(_) | RoomsRequest::Close(_) => {}
        RoomsRequest::Create { names, people } => {
            rooms.extend(names.into_iter().map(room));
            for (room, people) in rooms.iter_mut().zip(people) {
                room.people = people;
            }
        }
        RoomsRequest::Add { name } => rooms.push(room(name)),
        RoomsRequest::Change(changed) => {
            for new in changed {
                let old = rooms.iter_mut().find(|room| room.target == new.target);
                if let Some(old) = old {
                    *old = new;
                }
            }
        }
        RoomsRequest::Delete(target) => rooms.retain(|room| room.target != target),
        RoomsRequest::DeleteAll => rooms.clear(),
        RoomsRequest::SaveSettings(settings) => meeting.settings = settings,
    }
}

async fn run(mut control: CallControl, mut info: CallInfo) {
    control.send(CallUpdate::OwnIdentity {
        mri: OWN_MRI.to_owned(),
    });
    if !ring_out(&mut control, &info).await {
        end(&control, EndReason::Cancelled);
        return;
    }
    let lists = devices();
    let (mut input, mut output) = (DeviceChoice::SystemDefault, DeviceChoice::SystemDefault);
    // The engine joins meetings muted.
    let mut muted = info.kind == CallKind::Meeting;
    let mut video = Video {
        camera: info.video,
        incoming: true,
        wanted: HashSet::new(),
        sharer: None,
        blur: Arc::default(),
        applier: BackgroundApplier::default(),
        effects: None,
    };
    control.send(CallUpdate::ListenOnly(false));
    control.send(CallUpdate::Devices(lists.clone()));
    control.send(CallUpdate::Cameras(cameras()));
    control.send(CallUpdate::SharePicker(
        calling::screen::current_share_picker(),
    ));
    control.send(CallUpdate::Selected {
        input: input.clone(),
        output: output.clone(),
    });
    control.send(CallUpdate::Muted(muted));
    control.send(CallUpdate::Camera(video.camera));
    control.send(CallUpdate::State(CallState::Connected {
        since: Instant::now(),
    }));
    let by_id = info
        .meeting
        .as_ref()
        .is_some_and(|target| target.meeting_data.is_some());
    if by_id {
        control.send(CallUpdate::Lobby(true));
        if control
            .until_hangup(tokio::time::sleep(LOBBY_WAIT))
            .await
            .is_err()
        {
            end(&control, EndReason::LocalHangup);
            return;
        }
        control.send(CallUpdate::Lobby(false));
    }
    control.send(CallUpdate::Roster(roster(&info, None)));
    if info.kind == CallKind::Direct {
        // What a consulted transfer replaces; the engine learns it from the call's links.
        control.send(CallUpdate::ReplacementLink(calling::Replacement::of_call(
            "demo-call-link",
        )));
    }

    let talkers: Vec<Option<String>> = info
        .people
        .iter()
        .map(|person| Some(person.mri.clone()))
        .chain([None])
        .collect();
    let presenter = matches!(info.kind, CallKind::Group | CallKind::Meeting)
        .then(|| info.people.get(1))
        .flatten()
        .map(|person| person.mri.clone());
    let (share_from, share_until) = if info.kind == CallKind::Meeting {
        (MEETING_SHARE_TICKS.0, Some(MEETING_SHARE_TICKS.1))
    } else {
        (SHARE_AFTER_TICKS, None)
    };
    let mut ticker = tokio::time::interval(TICK);
    let mut tick = 0u32;
    let mut network = QualityTracker::default();
    let mut speaking: Option<String> = None;
    let mut held = false;
    let meeting = matches!(info.kind, CallKind::Meeting | CallKind::Group);
    let mut hands: Vec<(String, u64)> = Vec::new();
    let mut rooms = MeetingRooms::default();
    let mut next_rank = 1u64;
    let mut timer: Option<calling::MeetingTimerState> = None;
    let mut guests: Vec<RosterEntry> = Vec::new();
    let mut moderated = Moderated::default();
    // The tick from which live captions are on, once asked for (meetings only, as the engine).
    let mut captions_from: Option<u32> = None;
    // What runs, and the start on its way (at which tick, what), as in Rusty Teams' demo.
    let (mut recording_on, mut transcribing_on) = (false, false);
    let mut recording_start: Option<(u32, RecordingKind)> = None;
    loop {
        tokio::select! {
            command = control.recv() => match command {
                None | Some(CallCommand::Hangup) => {
                    end(&control, EndReason::LocalHangup);
                    return;
                }
                Some(CallCommand::Mute(command)) => {
                    muted = match command {
                        MuteCommand::Mute => true,
                        MuteCommand::Unmute => false,
                        MuteCommand::Toggle => !muted,
                    };
                    control.send(CallUpdate::Muted(muted));
                }
                Some(CallCommand::SelectInput(choice)) => {
                    input = choice;
                    control.send(CallUpdate::Selected { input: input.clone(), output: output.clone() });
                }
                Some(CallCommand::SelectOutput(choice)) => {
                    output = choice;
                    control.send(CallUpdate::Selected { input: input.clone(), output: output.clone() });
                }
                Some(CallCommand::RefreshDevices) => control.send(CallUpdate::Devices(lists.clone())),
                Some(CallCommand::SetCamera(on)) => {
                    video.camera = on && !held;
                    if !video.camera {
                        control.video.forget(&VideoKey::LocalCamera);
                        control.send(CallUpdate::VideoStopped(VideoKey::LocalCamera));
                    }
                    control.send(CallUpdate::Camera(video.camera));
                }
                Some(CallCommand::OpenWhiteboard { .. }) if info.kind == CallKind::Meeting => {
                    control.send(CallUpdate::WhiteboardUrl(NEW_WHITEBOARD_URL.to_owned()));
                }
                Some(CallCommand::SetBackground(choice)) => {
                    video.applier.apply(&video.blur, choice);
                }
                Some(CallCommand::SetCameraEffects(effects)) => video.blur.set_effects(effects),
                Some(CallCommand::SetVideoWants(wants)) => {
                    video.wanted = wants.into_iter().map(|want| want.mri).collect();
                }
                Some(CallCommand::StartShare(source)) => {
                    control.send(CallUpdate::LocalShare(Some(source)));
                }
                Some(CallCommand::StartPortalShare(kind)) => {
                    // The system dialog would ask which screen; the demo takes the first.
                    control.send(CallUpdate::LocalShare(Some(ShareSource {
                        id: 0,
                        kind,
                        title: String::new(),
                    })));
                }
                Some(CallCommand::StopShare) => control.send(CallUpdate::LocalShare(None)),
                Some(CallCommand::ListShareSources | CallCommand::RefreshShareSources) => {
                    control.send(CallUpdate::ShareSources(share_sources()));
                }
                Some(command @ (CallCommand::Hold(_) | CallCommand::HoldForSwitch)) => {
                    held = command != CallCommand::Hold(false);
                    if held && video.camera {
                        video.camera = false;
                        control.send(CallUpdate::Camera(false));
                    }
                    control.send(CallUpdate::Hold(if held { HoldState::Local } else { HoldState::Active }));
                    if command == CallCommand::HoldForSwitch {
                        control.send(CallUpdate::HeldForSwitch);
                    }
                }
                Some(CallCommand::BreakoutRooms(request)) => {
                    change_rooms(&mut rooms, request);
                    control.send(CallUpdate::BreakoutRooms(Ok(rooms.clone())));
                }
                Some(CallCommand::Merge { callee, .. }) => {
                    info.people.push(Person { mri: callee.mri, name: callee.display_name });
                    let sharer = video.sharer.as_deref();
                    control.send(CallUpdate::Roster(scene(&info, sharer, &hands, &guests, &moderated)));
                    control.send(CallUpdate::MergeResult { succeeded: true });
                }
                Some(command @ (CallCommand::RaiseHand(_) | CallCommand::LowerOwnHand)) if meeting => {
                    let up = matches!(command, CallCommand::RaiseHand(_));
                    hands.retain(|(mri, _)| mri != OWN_MRI);
                    if up {
                        hands.push((OWN_MRI.to_owned(), next_rank));
                        control.send(CallUpdate::OwnHand(Some(next_rank)));
                        next_rank += 1;
                    } else {
                        control.send(CallUpdate::OwnHand(None));
                    }
                    let sharer = video.sharer.as_deref();
                    control.send(CallUpdate::Roster(scene(&info, sharer, &hands, &guests, &moderated)));
                }
                Some(CallCommand::MeetingTimer(action)) if meeting => {
                    let next = calling::meeting_timer::apply_action(
                        timer.as_ref(),
                        action,
                        timer.as_ref().map_or(1, |timer| timer.sequence_number + 1),
                        calling::meeting_timer::now_epoch_ms(),
                    );
                    if let Some(next) = next {
                        timer = Some(next.clone());
                        control.send(CallUpdate::MeetingTimer(next));
                    }
                }
                // Teams sends your reaction back to you, as here.
                Some(CallCommand::SendReaction(reaction, _)) if meeting => {
                    control.send(CallUpdate::Reaction { mri: OWN_MRI.to_owned(), reaction });
                }
                Some(CallCommand::Admit { mri }) => {
                    guests
                        .iter_mut()
                        .filter(|guest| guest.mri == mri)
                        .for_each(|guest| guest.in_lobby = false);
                    let sharer = video.sharer.as_deref();
                    control.send(CallUpdate::Roster(scene(&info, sharer, &hands, &guests, &moderated)));
                }
                Some(CallCommand::AdmitAll) => {
                    guests.iter_mut().for_each(|guest| guest.in_lobby = false);
                    let sharer = video.sharer.as_deref();
                    control.send(CallUpdate::Roster(scene(&info, sharer, &hands, &guests, &moderated)));
                }
                Some(CallCommand::Deny { mri }) => {
                    guests.retain(|guest| guest.mri != mri);
                    let sharer = video.sharer.as_deref();
                    control.send(CallUpdate::Roster(scene(&info, sharer, &hands, &guests, &moderated)));
                }
                Some(CallCommand::MuteParticipant { mri }) if meeting => {
                    moderated.muted.insert(mri);
                    let sharer = video.sharer.as_deref();
                    control.send(CallUpdate::Roster(scene(&info, sharer, &hands, &guests, &moderated)));
                }
                Some(CallCommand::MuteAll) if meeting => {
                    let others = info.people.iter().map(|person| person.mri.clone());
                    moderated.muted.extend(others);
                    guests.iter_mut().filter(|guest| !guest.in_lobby).for_each(|guest| guest.muted = true);
                    let sharer = video.sharer.as_deref();
                    control.send(CallUpdate::Roster(scene(&info, sharer, &hands, &guests, &moderated)));
                }
                Some(CallCommand::RemoveParticipant { mri }) if meeting => {
                    hands.retain(|(hand, _)| *hand != mri);
                    guests.retain(|guest| guest.mri != mri);
                    if video.sharer.as_deref() == Some(mri.as_str()) {
                        video.sharer = None;
                        control.send(CallUpdate::ScreenShare(None));
                    }
                    moderated.removed.insert(mri);
                    let sharer = video.sharer.as_deref();
                    control.send(CallUpdate::Roster(scene(&info, sharer, &hands, &guests, &moderated)));
                }
                Some(CallCommand::SetCaptions(on)) if info.kind == CallKind::Meeting => {
                    let state = if on {
                        captions_from = Some(tick + CAPTIONS_START_TICKS);
                        CaptionState::Starting
                    } else {
                        captions_from = None;
                        CaptionState::Off
                    };
                    control.send(CallUpdate::Captions(state));
                }
                Some(CallCommand::StartRecording { kind, .. }) if info.kind != CallKind::Test => {
                    control.send(CallUpdate::RecordingPending(true));
                    recording_start = Some((tick + RECORDING_START_TICKS, kind));
                }
                Some(CallCommand::StopRecording { scope }) if info.kind != CallKind::Test => {
                    recording_on &= scope == StopScope::TranscriptionOnly;
                    transcribing_on &= scope == StopScope::RecordingOnly;
                    control.send(CallUpdate::Recording(recording_on));
                    control.send(CallUpdate::Transcribing(transcribing_on));
                }
                Some(CallCommand::Transfer { .. }) => {
                    control.send(CallUpdate::TransferResult { succeeded: true });
                    end(&control, EndReason::Remote(calling::EndKind::Forwarded));
                    return;
                }
                Some(CallCommand::SetIncomingVideo(enabled)) => {
                    video.incoming = enabled;
                    if !enabled {
                        for person in &info.people {
                            let key = VideoKey::Person(person.mri.clone());
                            control.video.forget(&key);
                            control.send(CallUpdate::VideoStopped(key));
                        }
                    }
                    control.send(CallUpdate::IncomingVideo(enabled));
                }
                Some(_) => {}
            },
            _ = ticker.tick() => {
                tick += 1;
                if tick.is_multiple_of(HEALTH_EVERY_TICKS) {
                    let sample =
                        demo_health_sample(tick / TICKS_PER_SECOND, video.camera, video.incoming);
                    control.send(CallUpdate::Health(demo_health(&mut network, &info, sample)));
                }
                // A recording starts with its transcription, as Teams does; "Start Transcription
                // Only" leaves the recording off.
                if let Some((at, kind)) = recording_start
                    && at <= tick
                {
                    recording_start = None;
                    recording_on = kind != RecordingKind::TranscriptOnly;
                    transcribing_on = true;
                    control.send(CallUpdate::Recording(recording_on));
                    control.send(CallUpdate::RecordingAudioOnly(kind == RecordingKind::AudioOnly));
                    control.send(CallUpdate::Transcribing(true));
                    control.send(CallUpdate::RecordingPending(false));
                }
                if held {
                    control.send(CallUpdate::Levels { local: 0.0, remote: 0.0 });
                    continue;
                }
                // The own microphone hears the room, quieter than the person talking.
                let local = if muted { 0.0 } else { speech(tick, 1.7) * 0.6 };
                // Nobody removed or muted speaks.
                let turn = talkers[(tick / TURN_TICKS) as usize % talkers.len()]
                    .clone()
                    .filter(|mri| !moderated.removed.contains(mri) && !moderated.muted.contains(mri));
                let remote = if turn.is_some() { speech(tick, 0.0) } else { 0.002 };
                control.send(CallUpdate::Levels { local, remote });
                if captions_from == Some(tick) {
                    control.send(CallUpdate::Captions(CaptionState::On));
                }
                let talking = turn
                    .as_ref()
                    .and_then(|mri| info.people.iter().find(|person| person.mri == *mri));
                if captions_from.is_some_and(|from| tick >= from)
                    && let Some(entry) = talking.and_then(|person| demo_caption(tick, person))
                {
                    control.send(CallUpdate::Caption(entry));
                }
                if turn != speaking {
                    speaking = turn;
                    control.send(CallUpdate::Speakers(speaking.iter().cloned().collect()));
                }
                if tick == share_from && presenter.is_some() {
                    video.sharer = presenter.clone();
                    control.send(CallUpdate::ScreenShare(video.sharer.clone()));
                    let sharer = video.sharer.as_deref();
                    control.send(CallUpdate::Roster(scene(&info, sharer, &hands, &guests, &moderated)));
                }
                if info.kind == CallKind::Meeting
                    && let Some(person) = info.people.first()
                {
                    if tick == WHITEBOARD_TICKS.0 {
                        control.send(CallUpdate::Whiteboard(Some(calling::ContentShare {
                            session_id: "demo-whiteboard".to_owned(),
                            presenter: Some(person.mri.clone()),
                            subject: "Whiteboard".to_owned(),
                            url: Some(DEMO_WHITEBOARD_URL.to_owned()),
                            whiteboard: true,
                        })));
                    } else if tick == WHITEBOARD_TICKS.1 {
                        control.send(CallUpdate::Whiteboard(None));
                    }
                }
                if Some(tick) == share_until && video.sharer.is_some() {
                    video.sharer = None;
                    control.send(CallUpdate::ScreenShare(None));
                    control.send(CallUpdate::Roster(scene(&info, None, &hands, &guests, &moderated)));
                }
                if meeting
                    && tick == REACTION_AFTER_TICKS
                    && let Some(person) = info.people.first()
                {
                    let mri = person.mri.clone();
                    control.send(CallUpdate::Reaction { mri, reaction: Reaction::Applause });
                }
                if meeting
                    && tick == HAND_AFTER_TICKS
                    && let Some(person) = info.people.get(1).or(info.people.first())
                {
                    hands.push((person.mri.clone(), next_rank));
                    next_rank += 1;
                    let sharer = video.sharer.as_deref();
                    control.send(CallUpdate::Roster(scene(&info, sharer, &hands, &guests, &moderated)));
                }
                let knocking = LOBBY_GUESTS.iter().find(|(_, _, after)| *after == tick);
                if info.kind == CallKind::Meeting
                    && let Some((mri, name, _)) = knocking
                {
                    guests.push(RosterEntry {
                        mri: (*mri).to_owned(),
                        display_name: (*name).to_owned(),
                        in_lobby: true,
                        ..RosterEntry::default()
                    });
                    let sharer = video.sharer.as_deref();
                    control.send(CallUpdate::Roster(scene(&info, sharer, &hands, &guests, &moderated)));
                }
                publish_video(&control, &info, &mut video, tick);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calls::Person;

    /// The made-up network turns poor by the engine's own rules a few seconds into its poor
    /// phase, and good again ten seconds after it, so the banner shows and goes in a demo call.
    #[test]
    fn demo_network_turns_poor_and_recovers() {
        let start = Instant::now();
        let mut tracker = QualityTracker::default();
        let levels: Vec<(u32, calling::NetworkLevel)> = (0..=60)
            .step_by(2)
            .map(|second| {
                let sample = demo_health_sample(second, true, true);
                let at = start + Duration::from_secs(u64::from(second));
                (second, tracker.observe(at, &sample).level)
            })
            .collect();
        let level_at = |second| levels.iter().find(|(at, _)| *at == second).unwrap().1;
        assert_eq!(level_at(8), calling::NetworkLevel::Good);
        assert_eq!(level_at(20), calling::NetworkLevel::Poor);
        assert_eq!(level_at(30), calling::NetworkLevel::Poor);
        assert_eq!(level_at(44), calling::NetworkLevel::Good);
        let good = demo_health_sample(4, false, false);
        assert!(good.loss_percent >= 0. && good.sent_kbps < 100. && good.received_kbps < 100.);
    }

    fn info(kind: CallKind) -> CallInfo {
        CallInfo {
            kind,
            title: "Ana".to_owned(),
            conversation_id: Some("demo-chat".to_owned()),
            people: vec![Person {
                mri: "8:orgid:ana".to_owned(),
                name: "Ana".to_owned(),
            }],
            incoming: false,
            video: false,
            meeting: None,
            thread_root: None,
        }
    }

    async fn next_state(handle: &mut CallHandle) -> CallState {
        loop {
            if let Some(CallUpdate::State(state)) = handle.updates.recv().await {
                return state;
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_outgoing_demo_call_rings_connects_and_ends_on_hangup() {
        let (mut handle, control) = call_channel();
        tokio::spawn(run(control, info(CallKind::Direct)));
        let mut progress = Vec::new();
        let connected = loop {
            match handle.updates.recv().await.expect("update") {
                CallUpdate::Progress(step) => progress.push(step),
                CallUpdate::State(state) => break state,
                _ => {}
            }
        };
        assert_eq!(progress, vec![Progress::Calling, Progress::Ringing]);
        assert!(matches!(connected, CallState::Connected { .. }));
        handle
            .commands
            .send(CallCommand::Mute(MuteCommand::Toggle))
            .expect("mute");
        loop {
            if let Some(CallUpdate::Muted(true)) = handle.updates.recv().await {
                break;
            }
        }
        handle.commands.send(CallCommand::Hangup).expect("hangup");
        assert_eq!(
            next_state(&mut handle).await,
            CallState::Ended {
                reason: EndReason::LocalHangup
            }
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_device_chosen_before_the_call_connects_is_used() {
        let (mut handle, control) = call_channel();
        let headset = DeviceChoice::Device("demo-headset".to_owned());
        handle
            .commands
            .send(CallCommand::SelectOutput(headset.clone()))
            .expect("select");
        tokio::spawn(run(control, info(CallKind::Direct)));
        let mut last = None;
        while let Ok(Some(update)) =
            tokio::time::timeout(Duration::from_secs(10), handle.updates.recv()).await
        {
            if let CallUpdate::Selected { output, .. } = update {
                last = Some(output);
            }
            if last.as_ref() == Some(&headset) {
                break;
            }
        }
        assert_eq!(last, Some(headset));
    }

    #[test]
    fn a_demo_caption_grows_word_by_word_until_its_final_result() {
        let ana = Person {
            mri: "8:orgid:ana".to_owned(),
            name: "Ana".to_owned(),
        };
        let results: Vec<CaptionEntry> = (0..TURN_TICKS)
            .filter_map(|tick| demo_caption(tick, &ana))
            .collect();
        let sentence = CAPTION_SENTENCES[0];
        assert!(results.iter().all(|entry| entry.id == "demo-caption-0"));
        assert_eq!(results[0].text, "Thanks everyone");
        assert!(
            results[..results.len() - 1]
                .iter()
                .all(|entry| entry.is_final == Some(false))
        );
        let last = results.last().expect("a final result");
        assert_eq!(last.is_final, Some(true));
        assert_eq!(last.text, sentence);
        assert_eq!(last.display_name, "Ana");
        let next = demo_caption(TURN_TICKS, &ana).expect("the next turn starts");
        assert_eq!(next.id, "demo-caption-1");
    }

    #[tokio::test(start_paused = true)]
    async fn captions_start_then_stream_in_a_meeting() {
        let (mut handle, control) = call_channel();
        let mut meeting = info(CallKind::Meeting);
        meeting.people = Vec::new();
        tokio::spawn(run(control, with_guests(meeting)));
        loop {
            if let Some(CallUpdate::State(CallState::Connected { .. })) =
                handle.updates.recv().await
            {
                break;
            }
        }
        handle
            .commands
            .send(CallCommand::SetCaptions(true))
            .expect("captions");
        let mut states = Vec::new();
        let caption = loop {
            match handle.updates.recv().await.expect("update") {
                CallUpdate::Captions(state) => states.push(state),
                CallUpdate::Caption(entry) => break entry,
                _ => {}
            }
        };
        assert_eq!(states, [CaptionState::Starting, CaptionState::On]);
        assert!(!caption.display_name.is_empty() && !caption.text.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn breakout_rooms_are_created_and_deleted() {
        let (mut handle, control) = call_channel();
        tokio::spawn(run(control, info(CallKind::Meeting)));
        for (request, expected) in [
            (
                RoomsRequest::Create {
                    names: vec!["Room 1".to_owned(), "Room 2".to_owned()],
                    people: Vec::new(),
                },
                2,
            ),
            (RoomsRequest::DeleteAll, 0),
        ] {
            let command = CallCommand::BreakoutRooms(request);
            handle.commands.send(command).expect("command");
            loop {
                let update = handle.updates.recv().await.expect("update");
                if let CallUpdate::BreakoutRooms(result) = update {
                    assert_eq!(result.expect("rooms").rooms.len(), expected);
                    break;
                }
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_call_goes_on_hold_for_another_and_takes_a_person_in() {
        let (mut handle, control) = call_channel();
        tokio::spawn(run(control, info(CallKind::Direct)));
        let send = |command| handle.commands.send(command).expect("command");
        send(CallCommand::HoldForSwitch);
        send(CallCommand::Merge {
            callee: calling::Callee {
                mri: "8:orgid:ben".to_owned(),
                display_name: "Ben".to_owned(),
            },
            replaces: calling::Replacement::of_call("link"),
            group_thread: None,
        });
        let (mut holds, mut people) = (Vec::new(), 0);
        loop {
            match handle.updates.recv().await.expect("update") {
                CallUpdate::Hold(hold) => holds.push(hold),
                // Only after the hold: the other call opens the microphone then.
                CallUpdate::HeldForSwitch => assert_eq!(holds, [HoldState::Local]),
                CallUpdate::Roster(roster) => people = roster.len(),
                CallUpdate::MergeResult { succeeded } => {
                    assert!(succeeded);
                    break;
                }
                _ => {}
            }
        }
        assert_eq!(holds.len(), 1);
        assert!(people >= 3, "{people}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_recording_starts_with_its_transcript_and_stops_in_parts() {
        let (mut handle, control) = call_channel();
        let mut meeting = info(CallKind::Meeting);
        meeting.people = Vec::new();
        tokio::spawn(run(control, with_guests(meeting)));
        loop {
            if let Some(CallUpdate::State(CallState::Connected { .. })) =
                handle.updates.recv().await
            {
                break;
            }
        }
        let send = |command| handle.commands.send(command).expect("command");
        send(CallCommand::StartRecording {
            kind: RecordingKind::AudioOnly,
            title: "Weekly sync".to_owned(),
            language: "en-US".to_owned(),
        });
        let mut seen = Vec::new();
        while seen.last() != Some(&CallUpdate::RecordingPending(false)) {
            if let update @ (CallUpdate::RecordingPending(_)
            | CallUpdate::Recording(_)
            | CallUpdate::RecordingAudioOnly(_)
            | CallUpdate::Transcribing(_)) = handle.updates.recv().await.expect("update")
            {
                seen.push(update);
            }
        }
        assert_eq!(
            seen,
            [
                CallUpdate::RecordingPending(true),
                CallUpdate::Recording(true),
                CallUpdate::RecordingAudioOnly(true),
                CallUpdate::Transcribing(true),
                CallUpdate::RecordingPending(false),
            ]
        );
        send(CallCommand::StopRecording {
            scope: StopScope::TranscriptionOnly,
        });
        let mut stopped = Vec::new();
        while stopped.len() < 2 {
            if let update @ (CallUpdate::Recording(_) | CallUpdate::Transcribing(_)) =
                handle.updates.recv().await.expect("update")
            {
                stopped.push(update);
            }
        }
        assert_eq!(
            stopped,
            [CallUpdate::Recording(true), CallUpdate::Transcribing(false)]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_meeting_guest_shares_a_screen_from_ten_to_forty_five_seconds() {
        let (mut handle, control) = call_channel();
        let mut meeting = info(CallKind::Meeting);
        meeting.people = Vec::new();
        let meeting = with_guests(meeting);
        let presenter = meeting.people[1].mri.clone();
        tokio::spawn(run(control, meeting));
        loop {
            if let Some(CallUpdate::State(CallState::Connected { .. })) =
                handle.updates.recv().await
            {
                break;
            }
        }
        // The paused test clock moves only on tokio's time.
        let connected = tokio::time::Instant::now();
        let mut shares = Vec::new();
        while shares.len() < 2 {
            if let Some(CallUpdate::ScreenShare(sharer)) = handle.updates.recv().await {
                shares.push((sharer, connected.elapsed().as_secs_f64().round()));
            }
        }
        assert_eq!(shares, [(Some(presenter), 10.), (None, 45.)]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_group_room_opens_without_ringing() {
        let (mut handle, control) = call_channel();
        let mut room = info(CallKind::Group);
        room.people = Vec::new();
        assert!(room.is_group_room());
        tokio::spawn(run(control, room));
        loop {
            match handle.updates.recv().await.expect("update") {
                CallUpdate::Progress(progress) => panic!("a room rings nobody: {progress:?}"),
                CallUpdate::State(CallState::Connected { .. }) => break,
                _ => {}
            }
        }
    }

    #[test]
    fn the_running_group_call_has_the_groups_people() {
        let mut call = info(CallKind::Meeting);
        call.people = Vec::new();
        call.conversation_id = Some(RUNNING_GROUP_CALL.to_owned());
        assert!(running_meeting(RUNNING_GROUP_CALL).is_some());
        let names: Vec<String> = with_guests(call)
            .people
            .into_iter()
            .map(|person| person.name)
            .collect();
        assert_eq!(names, ["Mei Lin", "Tomás Ortega"]);
    }

    #[tokio::test(start_paused = true)]
    async fn hanging_up_while_it_rings_cancels() {
        let (mut handle, control) = call_channel();
        tokio::spawn(run(control, info(CallKind::Direct)));
        handle.commands.send(CallCommand::Hangup).expect("hangup");
        assert_eq!(
            next_state(&mut handle).await,
            CallState::Ended {
                reason: EndReason::Cancelled
            }
        );
    }
}
