//! Joining Teams meetings, after Rusty Teams (`crates/app-state/src/call/join.rs` and
//! `prejoin.rs`): from a meeting chat, a meeting link or a meeting ID, through the pre-join
//! screen.

use crate::i18n::gettext;
use calling::{CallCommand, MeetingTarget, MuteCommand};
use store::{ChatRecord, Store};
use teams_core::{
    MeetingCode, MeetingLink, ThreadMeeting, find_meeting_link, meeting_code_from_id,
    parse_meeting_link,
};

use super::{CallInfo, CallKind};

/// What a meeting without a chat title is called on screen.
pub fn meeting_title() -> String {
    gettext("Meeting")
}

/// What a meeting without a chat title is called in what goes to Teams (the whiteboard's and the
/// recording's name, seen by everyone in the meeting): never translated.
pub const UNTITLED: &str = "Meeting";

pub fn not_found() -> String {
    gettext("Could not find that meeting")
}

pub fn bad_id() -> String {
    gettext("Enter the meeting ID from the invitation.")
}

pub fn unavailable() -> String {
    gettext("This meeting cannot be joined")
}

/// Rusty Teams' `calls.notice.not_connected` and `meet_now_failed`.
pub fn not_connected() -> String {
    gettext("Not connected to Teams yet")
}

pub fn meet_now_failed() -> String {
    gettext("Could not start the meeting")
}

/// The pre-join choices, under Rusty Teams' key and in its format.
pub const OPTIONS_KEY: &str = "prejoin_options";
const MEETING_KIND: &str = "meeting";

/// Teams offers Join in every meeting chat.
pub fn is_meeting_chat(chat: &ChatRecord) -> bool {
    chat.kind.eq_ignore_ascii_case(MEETING_KIND)
}

pub fn target_of(meeting: &ThreadMeeting) -> MeetingTarget {
    MeetingTarget {
        thread_id: meeting.thread_id.clone(),
        // The post a channel meeting is anchored to, as Rusty's call/join.rs passes it.
        message_id: meeting.message_id.clone(),
        tenant_id: meeting.tenant_id.clone(),
        organizer_id: meeting.organizer_id.clone(),
        meeting_data: None,
    }
}

/// A meeting to join, before Teams has looked it up.
#[derive(Debug, Clone, PartialEq)]
pub enum Join {
    /// The link names the meeting's thread.
    Target(MeetingTarget),
    /// A meeting ID with its passcode; Teams finds the meeting.
    Code(MeetingCode),
}

fn from_meeting_link(link: MeetingLink) -> Join {
    match link {
        MeetingLink::Thread(meeting) => Join::Target(target_of(&meeting)),
        MeetingLink::Code(code) => Join::Code(code),
    }
}

/// A Teams meeting link, as in an invitation or a message.
pub fn from_link(text: &str) -> Option<Join> {
    parse_meeting_link(text).map(from_meeting_link)
}

/// The channel post a channel meeting's link names (its last segment): the meeting's chat is
/// that post's replies. None for a meeting with a chat of its own.
pub fn thread_root(link: &str) -> Option<String> {
    match parse_meeting_link(link)? {
        // A link ends in `/0` when no post is anchored: teams-core keeps that `0`.
        MeetingLink::Thread(meeting) => meeting.message_id.filter(|id| id != "0"),
        MeetingLink::Code(_) => None,
    }
}

/// "Join with a meeting ID": the ID field also takes a whole invitation link.
pub fn from_id(meeting_id: &str, passcode: &str) -> Result<Join, String> {
    if let Some((_, link)) = find_meeting_link(meeting_id) {
        return Ok(from_meeting_link(link));
    }
    meeting_code_from_id(meeting_id, passcode)
        .map(Join::Code)
        .ok_or_else(bad_id)
}

/// Camera and microphone as you join; Teams remembers them for the next meeting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JoinOptions {
    pub camera_on: bool,
    pub mic_on: bool,
}

impl Default for JoinOptions {
    fn default() -> Self {
        JoinOptions {
            camera_on: false,
            mic_on: true,
        }
    }
}

impl JoinOptions {
    fn to_meta(self) -> String {
        format!(
            "camera={}\nmic={}",
            u8::from(self.camera_on),
            u8::from(self.mic_on)
        )
    }

    fn from_meta(text: &str) -> Self {
        let mut options = JoinOptions::default();
        for (key, value) in text.lines().filter_map(|line| line.split_once('=')) {
            match key {
                "camera" => options.camera_on = value == "1",
                "mic" => options.mic_on = value == "1",
                _ => {}
            }
        }
        options
    }

    pub fn load(store: &Store) -> Self {
        store
            .meta(OPTIONS_KEY)
            .ok()
            .flatten()
            .map(|text| JoinOptions::from_meta(&text))
            .unwrap_or_default()
    }

    pub fn save(self, store: &Store) {
        if let Err(error) = store.set_meta(OPTIONS_KEY, &self.to_meta()) {
            log::warn!("pre-join choices not saved: {error}");
        }
    }

    /// The engine joins meetings muted; the microphone comes on when it was on before joining.
    pub fn commands_after_join(self) -> Vec<CallCommand> {
        if self.mic_on {
            vec![CallCommand::Mute(MuteCommand::Unmute)]
        } else {
            Vec::new()
        }
    }
}

/// The meeting call, with the camera as chosen before joining.
pub fn info(
    target: MeetingTarget,
    title: String,
    conversation_id: Option<String>,
    thread_root: Option<String>,
    options: JoinOptions,
) -> CallInfo {
    CallInfo {
        kind: CallKind::Meeting,
        title,
        conversation_id,
        people: Vec::new(),
        incoming: false,
        video: options.camera_on,
        meeting: Some(target),
        thread_root,
    }
}

/// The post that anchors a channel meeting started here, as Rusty Teams'
/// `anchor_started_channel_meeting` (3df68f02): Meet Now joins `target` without one, and the
/// calling service posts "Meeting started". The channel's live `meeting` names that post once
/// it is there. Only a meeting `target`'s organizer organizes is ours: another meeting running
/// in the same channel keeps its own post. `None` when `target` already has a post.
pub fn started_post(
    target: &MeetingTarget,
    meeting: &calling::meeting::LiveMeeting,
) -> Option<String> {
    let message_id = meeting
        .message_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty() && *id != "0")?;
    let ours = meeting.organizer_id.as_deref().is_some_and(|organizer| {
        !organizer.is_empty() && organizer.eq_ignore_ascii_case(&target.organizer_id)
    });
    (target.message_id.is_none() && target.thread_id == meeting.thread_id && ours)
        .then(|| message_id.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_channel_meeting_started_here_is_anchored_to_its_own_post() {
        let channel = "19:channel@thread.tacv2";
        let target = MeetingTarget {
            thread_id: channel.into(),
            message_id: None,
            tenant_id: "tenant".into(),
            organizer_id: "8:orgid:Me".into(),
            meeting_data: None,
        };
        let live = |thread_id: &str, message_id: Option<&str>, organizer: Option<&str>| {
            calling::meeting::LiveMeeting {
                subject: None,
                started_at: None,
                attendance: Default::default(),
                thread_id: thread_id.into(),
                message_id: message_id.map(str::to_owned),
                conversation_url: None,
                expiration: None,
                organizer_id: organizer.map(str::to_owned),
                tenant_id: None,
                meeting_code: None,
                passcode: None,
            }
        };
        let mine = Some("8:orgid:me");
        assert_eq!(
            started_post(&target, &live(channel, Some(" 1790000000000 "), mine)),
            Some("1790000000000".to_owned())
        );
        // Another channel, someone else's meeting, or no organizer named: not ours.
        assert_eq!(
            started_post(&target, &live("19:other@thread.tacv2", Some("1"), mine)),
            None
        );
        assert_eq!(
            started_post(&target, &live(channel, Some("3"), Some("8:orgid:someone"))),
            None
        );
        assert_eq!(started_post(&target, &live(channel, Some("4"), None)), None);
        assert_eq!(
            started_post(&target, &live(channel, Some("4"), Some(""))),
            None
        );
        // No post yet.
        for anchor in [None, Some(""), Some("0")] {
            assert_eq!(started_post(&target, &live(channel, anchor, mine)), None);
        }
        // Anchored already: it keeps its post.
        let anchored = MeetingTarget {
            message_id: Some("1790000000000".into()),
            ..target
        };
        assert_eq!(
            started_post(&anchored, &live(channel, Some("2"), mine)),
            None
        );
    }

    const THREAD_LINK: &str = "https://teams.microsoft.com/l/meetup-join/19%3ameeting_abc%40thread.v2/0?context=%7b%22Tid%22%3a%22tenant-1%22%2c%22Oid%22%3a%22organizer-1%22%7d";

    #[test]
    fn a_meeting_link_names_the_meeting() {
        let Some(Join::Target(target)) = from_link(THREAD_LINK) else {
            panic!("a meeting link");
        };
        assert_eq!(target.thread_id, "19:meeting_abc@thread.v2");
        assert_eq!(target.tenant_id, "tenant-1");
        assert_eq!(target.organizer_id, "organizer-1");
        assert!(from_link("https://example.com/").is_none());
    }

    fn channel_link(post: &str) -> String {
        format!(
            "https://teams.microsoft.com/l/meetup-join/19%3achan%40thread.tacv2/{post}?context=%7b%22Tid%22%3a%22t%22%2c%22Oid%22%3a%22o%22%7d"
        )
    }

    #[test]
    fn a_channel_meeting_link_names_the_post_its_chat_replies_to() {
        assert_eq!(thread_root(&channel_link("1700")).as_deref(), Some("1700"));
        assert_eq!(thread_root(THREAD_LINK), None);
        assert_eq!(
            thread_root("https://teams.microsoft.com/meet/312456789012"),
            None
        );
    }

    #[test]
    fn the_meeting_id_field_takes_an_id_or_a_link() {
        assert!(matches!(
            from_id("312 456 789 012", "Ab12Cd"),
            Ok(Join::Code(_))
        ));
        assert!(matches!(from_id(THREAD_LINK, ""), Ok(Join::Target(_))));
        assert_eq!(from_id("not an id", ""), Err(bad_id()));
        assert_eq!(from_id("", ""), Err(bad_id()));
    }

    #[test]
    fn join_choices_survive_the_store_text_and_unmute_only_with_the_mic_on() {
        let options = JoinOptions {
            camera_on: true,
            mic_on: false,
        };
        assert_eq!(JoinOptions::from_meta(&options.to_meta()), options);
        assert_eq!(JoinOptions::from_meta("junk"), JoinOptions::default());
        assert!(options.commands_after_join().is_empty());
        assert_eq!(
            JoinOptions::default().commands_after_join(),
            vec![CallCommand::Mute(MuteCommand::Unmute)]
        );
    }
}
