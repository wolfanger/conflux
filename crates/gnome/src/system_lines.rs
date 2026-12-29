//! The system lines of a chat in the user's language: people who come and go, a new name, calls and
//! recordings. teams-core writes them in English; here the same sentences are built again from the
//! event's data, and untranslated they are teams-core's word for word (the tests compare them).
//! Only for the screen: teams-core's English stays in the cache, in quotes and in what goes to
//! Teams.

use store::{ChatRecord, MessageRecord, Store};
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

/// The chat list's line when the chat's last message is a system event. The cache keeps only the
/// English line; its event is the message sent at that time, when the cache has that too. None:
/// the line shows as it is kept.
pub fn chat_list_line(store: &Store, chat: &ChatRecord) -> Option<String> {
    let kept = chat.last_message_preview.as_deref()?;
    if chat.last_message_sender_id.is_some() || !teams_core::is_event_preview(kept) {
        return None;
    }
    let until = chat.preview_at? + chrono::Duration::milliseconds(1);
    let messages = store.messages(&chat.id, Some(until), 1).ok()?;
    let (english, line) = short_line(messages.first()?)?;
    (english == kept).then_some(line)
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

/// An event's line in the chat list, shorter than in the chat: teams-core's English, which the
/// cache keeps, and the one to show. Only these events change the chat list's line.
fn short_line(record: &MessageRecord) -> Option<(&'static str, String)> {
    use teams_core::*;
    if let Some(event) = roster_event::roster_event(record) {
        if event.change != RosterChange::Added {
            return None;
        }
        // Someone who added only themselves joined; a member without an id is someone else.
        let joined = event.unknown_members == 0
            && event.initiator_id.is_some()
            && !event.member_ids.is_empty()
            && event
                .member_ids
                .iter()
                .all(|id| Some(id) == event.initiator_id.as_ref());
        return Some(if joined {
            (USER_JOINED_PREVIEW, gettext("User joined"))
        } else {
            (USER_ADDED_PREVIEW, gettext("User added"))
        });
    }
    match call_event(record)?.phase {
        CallPhase::RecordingStarted => {
            Some((RECORDING_STARTED_PREVIEW, gettext("Recording has started")))
        }
        CallPhase::RecordingStopped => {
            Some((RECORDING_STOPPED_PREVIEW, gettext("Recording has stopped")))
        }
        CallPhase::RecordingSaved => Some((RECORDING_READY_PREVIEW, gettext("Recording is ready"))),
        CallPhase::TranscriptStarted => {
            Some((TRANSCRIPT_PREVIEW, gettext("Transcript is available")))
        }
        CallPhase::Started | CallPhase::Ended => None,
    }
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone, Utc};

    use super::*;

    const CHANGES: [RosterChange; 7] = [
        RosterChange::Added,
        RosterChange::Removed,
        RosterChange::Left,
        RosterChange::Renamed,
        RosterChange::AppAdded,
        RosterChange::Invited,
        RosterChange::MeetingNamed,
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

    #[test]
    fn short_lines_are_teams_cores_in_english() {
        let calls = PHASES.map(|phase| call(phase, CallType::Meeting, None).to_json());
        let rosters = CHANGES.map(|change| roster(change, 1, true).to_json());
        let mut joined = roster(RosterChange::Added, 1, true);
        joined.member_ids = vec!["ann".into()];
        let events = calls.into_iter().chain(rosters).chain([joined.to_json()]);
        let lines: Vec<&str> = events
            .filter_map(|event| short_line(&record(event)))
            .map(|(english, line)| {
                assert!(teams_core::is_event_preview(english));
                assert_eq!(line, english);
                english
            })
            .collect();
        assert_eq!(
            lines,
            [
                "Recording has started",
                "Recording has stopped",
                "Recording is ready",
                "Transcript is available",
                "User added",
                "User joined",
            ]
        );
    }

    #[test]
    fn the_chat_list_takes_its_line_from_the_cached_event_only() {
        let store = Store::open_in_memory().unwrap();
        let event = record(call(CallPhase::RecordingSaved, CallType::Meeting, None).to_json());
        let chat = |line: &str, sender: Option<&str>| ChatRecord {
            id: "chat".into(),
            preview_at: Some(event.created_at),
            last_message_preview: Some(line.into()),
            last_message_sender_id: sender.map(str::to_owned),
            ..ChatRecord::default()
        };
        let ready = chat("Recording is ready", None);
        // Only the English line is known.
        assert_eq!(chat_list_line(&store, &ready), None);
        store.upsert_messages(std::slice::from_ref(&event)).unwrap();
        assert_eq!(
            chat_list_line(&store, &ready).as_deref(),
            Some("Recording is ready")
        );
        // Another event's line, the same words from a person, and any other text.
        assert_eq!(chat_list_line(&store, &chat("User added", None)), None);
        let written = chat("Recording is ready", Some("ann"));
        assert_eq!(chat_list_line(&store, &written), None);
        assert_eq!(chat_list_line(&store, &chat("Lunch?", None)), None);
    }
}
