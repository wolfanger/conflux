//! The system lines of a chat in the user's language: people who come and go, a new name, calls and
//! recordings. teams-core writes them in English; here the same sentences are built again from the
//! event's data, and untranslated they are teams-core's word for word (the tests compare them).
//! Only for the screen: teams-core's English stays in the cache, in quotes and in what goes to
//! Teams. The chat list's line is kept as finished English text, so its fixed texts are known by the
//! whole text (`chat_list_line`).

use store::{ChatRecord, MessageRecord};
use teams_core::roster_event::{RosterChange, RosterEvent, SharedHistory, roster_event};
use teams_core::{CallEvent, CallPhase, CallType, call_event};

use crate::i18n::{gettext, pgettext, tr, trn};

/// The line of a system event in its chat; none for any other message.
pub fn line(record: &MessageRecord) -> Option<String> {
    if let Some(event) = roster_event(record) {
        return Some(roster_line(&event));
    }
    call_event(record).map(|event| call_line(&event))
}

/// The chat list's line in the user's language, when the cache keeps one of teams-core's fixed
/// English texts (the `*_PREVIEW` constants of its `preview.rs`); none for any other line, which
/// shows as it is kept. As Rusty Teams' `localized_preview`, by the whole text only.
///
/// The line of an event has no sender (`ChatPreview::from_record`), so the same words from a person
/// stay as written. Nothing in the chat's row tells a file's "Sent a file" from a person who wrote
/// just that: theirs is translated too, as in Rusty Teams.
pub fn chat_list_line(chat: &ChatRecord) -> Option<String> {
    let kept = chat.last_message_preview.as_deref()?;
    let written = chat
        .last_message_sender_id
        .as_deref()
        .is_some_and(|sender| !sender.is_empty());
    if written && teams_core::is_event_preview(kept) {
        return None;
    }
    fixed_line(kept)
}

fn fixed_line(english: &str) -> Option<String> {
    Some(match english {
        // `message_preview`: a message without text, by what it holds.
        // Translators: after who sent it, "You: Sent an image" or "Ann: Sent an image".
        teams_core::IMAGE_PREVIEW => gettext("Sent an image"),
        teams_core::GIF_PREVIEW => gettext("📷 GIF"),
        teams_core::VIDEO_PREVIEW => gettext("🎥 Video"),
        // `fixed_label`: by the kind of its attachments; the card's is `attachment_label`'s.
        // Translators: after who sent it, "You: Sent a file" or "Ann: Sent a file".
        teams_core::FILE_PREVIEW => gettext("Sent a file"),
        // Translators: after who sent it, "You: Sent a card" or "Ann: Sent a card".
        teams_core::CARD_PREVIEW => gettext("Sent a card"),
        // Translators: after who did it, "You: Forwarded a message" or "Ann: Forwarded a message".
        teams_core::FORWARD_PREVIEW => gettext("Forwarded a message"),
        teams_core::AUDIO_PREVIEW => gettext("🎙 Audio message"),
        teams_core::LOOP_PREVIEW => gettext("Loop component"),
        // `call_phase_preview`: recordings and transcripts.
        teams_core::RECORDING_STARTED_PREVIEW => gettext("Recording has started"),
        teams_core::RECORDING_STOPPED_PREVIEW => gettext("Recording has stopped"),
        teams_core::RECORDING_READY_PREVIEW => gettext("Recording is ready"),
        teams_core::TRANSCRIPT_PREVIEW => gettext("Transcript is available"),
        // `added_preview`: people who were added or came by themselves.
        teams_core::USER_ADDED_PREVIEW => gettext("User added"),
        teams_core::USER_JOINED_PREVIEW => gettext("User joined"),
        teams_core::BOT_ADDED_PREVIEW => gettext("Bot added"),
        teams_core::MEETING_STARTED_PREVIEW => gettext("Meeting started"),
        teams_core::MEETING_ENDED_PREVIEW => gettext("Meeting ended"),
        _ => return None,
    })
}

fn roster_line(event: &RosterEvent) -> String {
    let actor = event
        .initiator_name
        .clone()
        .unwrap_or_else(|| gettext("Someone"));
    match event.change {
        RosterChange::Left => tr!("{actor} left the chat.", actor = actor),
        RosterChange::Renamed => match &event.topic {
            Some(topic) => tr!(
                "{actor} changed the group name to {topic}.",
                actor = actor,
                topic = topic,
            ),
            None => tr!(
                "{actor} removed the group name for this conversation.",
                actor = actor,
            ),
        },
        RosterChange::MeetingNamed => tr!(
            "{actor} named the meeting {topic}.",
            actor = actor,
            topic = event.topic.as_deref().unwrap_or_default(),
        ),
        RosterChange::AppAdded => match &event.app_name {
            Some(app) => tr!("{actor} added {app} to the chat.", actor = actor, app = app),
            None => tr!("{actor} added an app to the chat.", actor = actor),
        },
        RosterChange::AppRemoved => tr!(
            "{actor} removed {people} from the chat.",
            actor = actor,
            people = event.app_name.clone().unwrap_or_else(|| {
                // Translators: an app without a name in "{actor} removed {people} from the chat.".
                gettext("an app")
            }),
        ),
        RosterChange::MessagePinned => tr!("{actor} pinned a message.", actor = actor),
        RosterChange::MessageUnpinned => tr!("{actor} unpinned a message.", actor = actor),
        RosterChange::PictureChanged => {
            tr!("{actor} changed the group profile picture.", actor = actor)
        }
        RosterChange::RetentionDeleted => {
            gettext("We've deleted older messages due to your org's retention policy.")
        }
        RosterChange::EarlierHidden => {
            gettext("You won't see messages that were sent before you joined the chat.")
        }
        RosterChange::Invited => trn!(
            "{people} was invited to the meeting.",
            "{people} were invited to the meeting.",
            event.member_ids.len(),
            people = people(event, |position| match position {
                0 => gettext("Someone"),
                // Translators: the second of two people in "{people} were invited to the
                // meeting.", as in "Someone and Someone": write it as inside a sentence.
                _ => pgettext("second person invited", "Someone"),
            }),
        ),
        RosterChange::Removed => tr!(
            "{actor} removed {people} from the chat.",
            actor = actor,
            people = people(event, someone_acted_on),
        ),
        RosterChange::Added => {
            let people = people(event, someone_acted_on);
            match event.history {
                SharedHistory::None => tr!(
                    "{actor} added {people} to the chat.",
                    actor = actor,
                    people = people,
                ),
                SharedHistory::All => tr!(
                    "{actor} added {people} to the chat and shared all chat history.",
                    actor = actor,
                    people = people,
                ),
                SharedHistory::Days(days) => trn!(
                    "{actor} added {people} to the chat and shared chat history from the past day.",
                    "{actor} added {people} to the chat and shared chat history from the past {days} days.",
                    days,
                    actor = actor,
                    people = people,
                    days = days,
                ),
            }
        }
    }
}

fn someone_acted_on(_position: usize) -> String {
    // Translators: an unknown person in "{actor} added {people} to the chat." and "{actor} removed
    // {people} from the chat.": write it as inside those sentences.
    pgettext("person added or removed", "Someone")
}

/// The people an event is about, as teams-core lists them: "Ann", "Ann and Bob", "Ann and 3
/// others". Someone who added others and is in the list too is left out. `unnamed`: who stands at
/// this position without a name.
fn people(event: &RosterEvent, unnamed: impl Fn(usize) -> String) -> String {
    let among_others = event.change == RosterChange::Added
        && event.member_ids.len() > 1
        && event.initiator_id.is_some();
    let names: Vec<Option<&str>> = event
        .member_ids
        .iter()
        .zip(&event.member_names)
        .filter(|(id, _)| !among_others || event.initiator_id.as_ref() != Some(*id))
        .map(|(_, name)| name.as_deref())
        .collect();
    let name = |position: usize| names[position].map_or_else(|| unnamed(position), str::to_owned);
    match names.len() {
        0 => String::new(),
        1 => name(0),
        // Translators: two people in a sentence, "Ann and Bob".
        2 => tr!("{first} and {second}", first = name(0), second = name(1)),
        count => trn!(
            "{actor} and {n} other",
            "{actor} and {n} others",
            count - 1,
            actor = name(0),
            n = count - 1,
        ),
    }
}

fn call_line(event: &CallEvent) -> String {
    let duration = event
        .duration_seconds
        .filter(|_| !event.is_recording())
        .map(duration);
    match (event.phase, event.call_type, duration) {
        // Translators: {duration} is how long it took, "1h 2m 3s".
        (CallPhase::Ended, CallType::Call, Some(duration)) => {
            tr!("Call ended {duration}", duration = duration)
        }
        // Translators: {duration} is how long it took, "1h 2m 3s".
        (CallPhase::Ended, CallType::Meeting, Some(duration)) => {
            tr!("Meeting ended {duration}", duration = duration)
        }
        // Teams gives a start no duration; teams-core would show one.
        (CallPhase::Started, _, Some(duration)) => format!("{} {duration}", call_title(event)),
        _ => call_title(event),
    }
}

/// `CallEvent::title` of a call that was not missed.
fn call_title(event: &CallEvent) -> String {
    match (event.phase, event.call_type) {
        (CallPhase::Started, CallType::Call) => gettext("Call started"),
        (CallPhase::Ended, CallType::Call) => gettext("Call ended"),
        (CallPhase::Started, CallType::Meeting) => gettext("Meeting started"),
        (CallPhase::Ended, CallType::Meeting) => gettext("Meeting ended"),
        (CallPhase::RecordingStarted, _) => gettext("Recording has started"),
        (CallPhase::RecordingStopped, _) => gettext("Recording stopped"),
        (CallPhase::RecordingSaved, _) => gettext("Recording is ready"),
        (CallPhase::TranscriptStarted, _) => gettext("Transcription has started"),
    }
}

/// "1h 2m 3s", as `teams_core::format_duration`.
fn duration(seconds: u64) -> String {
    let (hours, minutes, rest) = (seconds / 3600, seconds % 3600 / 60, seconds % 60);
    let mut parts = Vec::new();
    if hours > 0 {
        // Translators: hours in a duration, "1h 2m 3s".
        parts.push(tr!("{hours}h", hours = hours));
    }
    if minutes > 0 || (hours > 0 && rest > 0) {
        // Translators: minutes in a duration, "1h 2m 3s".
        parts.push(tr!("{minutes}m", minutes = minutes));
    }
    if rest > 0 || (hours == 0 && minutes == 0) {
        // Translators: seconds in a duration, "1h 2m 3s".
        parts.push(tr!("{seconds}s", seconds = rest));
    }
    parts.join(" ")
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone, Utc};

    use super::*;

    const CHANGES: [RosterChange; 13] = [
        RosterChange::Added,
        RosterChange::Removed,
        RosterChange::Left,
        RosterChange::Renamed,
        RosterChange::AppAdded,
        RosterChange::Invited,
        RosterChange::MeetingNamed,
        RosterChange::AppRemoved,
        RosterChange::MessagePinned,
        RosterChange::MessageUnpinned,
        RosterChange::PictureChanged,
        RosterChange::RetentionDeleted,
        RosterChange::EarlierHidden,
    ];
    const PHASES: [CallPhase; 6] = [
        CallPhase::Started,
        CallPhase::Ended,
        CallPhase::RecordingStarted,
        CallPhase::RecordingStopped,
        CallPhase::RecordingSaved,
        CallPhase::TranscriptStarted,
    ];

    /// "ann" does it; the first `count` of these people are in it.
    fn roster(change: RosterChange, count: usize, named: bool) -> RosterEvent {
        let people = [("bea", "Bea"), ("ann", "Ann"), ("cy", "Cy"), ("dan", "Dan")];
        let people = &people[..count];
        RosterEvent {
            change,
            initiator_id: Some("ann".into()),
            initiator_name: named.then(|| "Ann".into()),
            member_ids: people.iter().map(|(id, _)| (*id).into()).collect(),
            member_names: people
                .iter()
                .map(|(_, name)| named.then(|| (*name).into()))
                .collect(),
            unknown_members: 0,
            history: SharedHistory::None,
            topic: named.then(|| "Lunch {people}".into()),
            app_name: named.then(|| "Polls".into()),
        }
    }

    fn call(phase: CallPhase, call_type: CallType, duration_seconds: Option<u64>) -> CallEvent {
        CallEvent {
            phase,
            call_type,
            call_id: "call".into(),
            duration_seconds,
            initiator_id: None,
            initiator_name: None,
            participant_ids: Vec::new(),
            participant_names: Vec::new(),
            recording: None,
            huddle: false,
        }
    }

    fn record(event_json: String) -> MessageRecord {
        MessageRecord {
            conversation_id: "chat".into(),
            message_id: "1".into(),
            created_at: Utc.with_ymd_and_hms(2026, 12, 1, 9, 0, 0).unwrap(),
            attachments_json: "[]".into(),
            reactions_json: "[]".into(),
            mentions_json: "[]".into(),
            links_json: "[]".into(),
            call_event_json: Some(event_json),
            ..MessageRecord::default()
        }
    }

    #[test]
    fn roster_lines_are_teams_cores_in_english() {
        let english = |event: &RosterEvent| {
            event.text(|_, name| name.map_or_else(|| "Someone".to_owned(), str::to_owned))
        };
        let histories = [
            SharedHistory::None,
            SharedHistory::All,
            SharedHistory::Days(0),
            SharedHistory::Days(1),
            SharedHistory::Days(7),
        ];
        for change in CHANGES {
            for (count, named) in (0..=4).flat_map(|count| [(count, true), (count, false)]) {
                for history in histories {
                    let mut event = roster(change, count, named);
                    event.history = history;
                    assert_eq!(roster_line(&event), english(&event), "{event:?}");
                    event.initiator_id = None;
                    assert_eq!(roster_line(&event), english(&event), "{event:?}");
                }
            }
        }
        assert_eq!(
            line(&record(roster(RosterChange::Added, 4, true).to_json())).as_deref(),
            Some("Ann added Bea and 2 others to the chat.")
        );
    }

    #[test]
    fn call_lines_are_teams_cores_in_english() {
        let durations = [0, 5, 60, 62, 3600, 3605, 3660, 3723, 90_000].map(Some);
        for phase in PHASES {
            for call_type in [CallType::Call, CallType::Meeting] {
                for seconds in durations.into_iter().chain([None]) {
                    let event = call(phase, call_type, seconds);
                    assert_eq!(call_line(&event), event.plain_text());
                    let record = record(event.to_json());
                    assert_eq!(line(&record), Some(teams_core::readable_text(&record)));
                }
            }
        }
    }

    #[test]
    fn other_messages_have_no_line() {
        assert_eq!(line(&MessageRecord::default()), None);
    }

    /// Every fixed chat list text of teams-core, by the names in its source: a new one there, or
    /// other words, must be taken up in `fixed_line`.
    #[test]
    fn the_fixed_chat_list_texts_are_teams_cores() {
        let source = include_str!("../../core/src/preview.rs");
        let texts: Vec<String> = source
            .lines()
            .filter_map(|line| line.strip_prefix("pub const "))
            .filter_map(|line| line.split_once("_PREVIEW: &str = \""))
            .map(|(_, text)| {
                let text = text.strip_suffix("\";").expect("a text on one line");
                match text.strip_prefix("\\u{").and_then(|t| t.split_once('}')) {
                    Some((code, rest)) => {
                        let sign = u32::from_str_radix(code, 16).ok().and_then(char::from_u32);
                        format!("{}{rest}", sign.expect("a character"))
                    }
                    None => text.to_owned(),
                }
            })
            .collect();
        assert_eq!(texts.len(), 17, "{texts:?}");
        for text in &texts {
            assert_eq!(fixed_line(text).as_ref(), Some(text));
        }
        let events = texts
            .iter()
            .filter(|text| teams_core::is_event_preview(text))
            .count();
        assert_eq!(events, 9);
    }

    #[test]
    fn only_a_whole_fixed_text_is_translated_in_the_chat_list() {
        let line = |text: &str, sender: Option<&str>| {
            chat_list_line(&ChatRecord {
                last_message_preview: Some(text.into()),
                last_message_sender_id: sender.map(str::to_owned),
                ..ChatRecord::default()
            })
        };
        assert!(line("Sent a file", Some("ann")).is_some());
        assert!(line("Recording is ready", None).is_some());
        // Written by a person: an event's line has no sender.
        assert_eq!(line("Recording is ready", Some("ann")), None);
        for text in [
            "Sent a file.",
            "sent a file",
            "Sent a file to Bea",
            "Lunch?",
            "",
        ] {
            assert_eq!(line(text, Some("ann")), None, "{text}");
        }
        assert_eq!(chat_list_line(&ChatRecord::default()), None);
    }
}
