//! Joining Teams meetings, after Rusty Teams (`crates/app-state/src/call/join.rs` and
//! `prejoin.rs`): from a meeting chat, a meeting link or a meeting ID, through the pre-join
//! screen.

use calling::{CallCommand, MeetingTarget, MuteCommand};
use store::{ChatRecord, MessageRecord, Store};
use teams_core::{
    MeetingCode, MeetingLink, ThreadMeeting, find_meeting_link, meeting_code_from_id,
    meeting_link_in_html, parse_meeting_link,
};

use super::{CallInfo, CallKind};

pub const MEETING_TITLE: &str = "Meeting";
pub const NOT_FOUND: &str = "Could not find that meeting";
pub const BAD_ID: &str = "Enter the meeting ID from the invitation.";
pub const UNAVAILABLE: &str = "This meeting cannot be joined";
/// The pre-join choices, under Rusty Teams' key and in its format.
const OPTIONS_KEY: &str = "prejoin_options";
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

/// A channel meeting joined without its link (the channel's Join): its post is the newest of the
/// channel's messages (oldest first) whose join link names that post itself.
pub fn meeting_post(messages: &[MessageRecord]) -> Option<String> {
    messages
        .iter()
        .rev()
        .find(|message| {
            meeting_link_in_html(&message.body_html)
                .and_then(|link| thread_root(&link))
                .is_some_and(|root| root == message.message_id)
        })
        .map(|post| post.message_id.clone())
}

/// "Join with a meeting ID": the ID field also takes a whole invitation link.
pub fn from_id(meeting_id: &str, passcode: &str) -> Result<Join, &'static str> {
    if let Some((_, link)) = find_meeting_link(meeting_id) {
        return Ok(from_meeting_link(link));
    }
    meeting_code_from_id(meeting_id, passcode)
        .map(Join::Code)
        .ok_or(BAD_ID)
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

#[cfg(test)]
mod tests {
    use super::*;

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

    fn post(id: &str, html: &str) -> MessageRecord {
        MessageRecord {
            message_id: id.to_owned(),
            body_html: html.to_owned(),
            ..MessageRecord::default()
        }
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
    fn the_meeting_post_is_the_newest_one_linking_to_itself() {
        let link = |id| format!("<p><a href=\"{}\">Join</a></p>", channel_link(id));
        let messages = [
            post("1", &link("1")),
            post("2", &link("2")),
            // A reply passing the first meeting's link on is not a meeting post.
            post("3", &link("1")),
            post("4", "<p>Thanks</p>"),
        ];
        assert_eq!(meeting_post(&messages).as_deref(), Some("2"));
        assert_eq!(meeting_post(&messages[2..]), None);
    }

    #[test]
    fn the_meeting_id_field_takes_an_id_or_a_link() {
        assert!(matches!(
            from_id("312 456 789 012", "Ab12Cd"),
            Ok(Join::Code(_))
        ));
        assert!(matches!(from_id(THREAD_LINK, ""), Ok(Join::Target(_))));
        assert_eq!(from_id("not an id", ""), Err(BAD_ID));
        assert_eq!(from_id("", ""), Err(BAD_ID));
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
