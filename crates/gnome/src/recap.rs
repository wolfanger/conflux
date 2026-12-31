//! A meeting chat's Recap without GTK, after Rusty Teams' `crates/app-base/src/recap.rs` (texts,
//! labels, the transcript search, file names), the listing cache of
//! `crates/app/src/views/conversation/recap.rs` and the demo's recordings of
//! `crates/app-base/src/demo_recap.rs`. A meeting chat with recordings has one per meeting
//! (occurrence); for the one picked the Recap shows the recording, its transcript, who attended
//! and the files shared in the chat. `chatsvc::Recap` reads them.

use crate::format::{Clock, day_label};
use crate::i18n::{gettext, tr, trn};
use std::collections::VecDeque;

use chatsvc::{AttendanceReport, Occurrence, RecordingDetails, TranscriptTurn};
use chrono::{DateTime, NaiveDate, TimeZone, Utc};

pub fn title() -> String {
    gettext("Recap")
}

/// Rusty Teams' "View recap" on a meeting's recording.
pub fn view_recap() -> String {
    gettext("View Recap")
}

pub fn no_transcript() -> String {
    gettext("No transcript for this recording.")
}

pub fn no_lines() -> String {
    gettext("No lines match.")
}

pub fn no_attendees() -> String {
    gettext("No attendees recorded.")
}

/// Someone's part in the meeting, as the service names it; one it does not know stays as it is.
pub fn role_label(role: &str) -> String {
    match role {
        "Organizer" => gettext("Organizer"),
        "Presenter" => gettext("Presenter"),
        "Attendee" => gettext("Attendee"),
        other => other.to_owned(),
    }
}

/// The report's summary, as Teams': how many came, how long the meeting was and how long people
/// stayed on average. The meeting's length is left out while the report does not tell it.
pub fn attendance_summary(report: &AttendanceReport) -> Vec<(String, String)> {
    let mut summary = vec![(gettext("Participants"), report.people.len().to_string())];
    if report.meeting_seconds() > 0 {
        summary.push((
            gettext("Meeting duration"),
            span_label(report.meeting_seconds()),
        ));
    }
    summary.push((
        gettext("Average attendance time"),
        span_label(report.average_seconds()),
    ));
    summary
}

pub fn attendance_off() -> String {
    gettext("Attendance reports are turned off for your organization.")
}

pub fn attendance_failed() -> String {
    gettext("Attendance could not be loaded.")
}

pub fn delete_question() -> String {
    gettext("Delete This Recording for Everyone?")
}

pub fn search_placeholder() -> String {
    gettext("Search transcript")
}

pub fn audio_only() -> String {
    gettext("Audio only")
}
pub const RECORDING_EXTENSION: &str = "mp4";
const URGENT_EXPIRY_DAYS: i64 = 7;
const SECONDS_PER_MINUTE: u64 = 60;
const SECONDS_PER_HOUR: u64 = 3600;
/// Meeting chats whose listing is kept; the one listed longest ago goes first.
const MAX_LISTED_CHATS: usize = 32;

/// The meeting whose recording a chat's "Recording is ready" line is: Rusty Teams' Recap opens
/// at the occurrence of that message (`open_recording` in `conversation/recap.rs`).
pub fn occurrence_of(occurrences: &[Occurrence], message_id: &str) -> Option<usize> {
    occurrences
        .iter()
        .position(|occurrence| occurrence.message_id == message_id)
}

/// A session with only a transcript has no recording card.
pub fn shows_recording(details: Option<&RecordingDetails>) -> bool {
    !details.is_some_and(|details| details.transcript_only)
}

pub fn expiry_label(days: i64) -> String {
    match days {
        0 => gettext("Expires today"),
        days => trn!(
            "Expires in {days} day",
            "Expires in {days} days",
            days,
            days = days,
        ),
    }
}

/// Under a week left, the expiry shows as a warning.
pub fn expiry_is_urgent(days: i64) -> bool {
    days < URGENT_EXPIRY_DAYS
}

pub fn clock_label(seconds: u64) -> String {
    let hours = seconds / SECONDS_PER_HOUR;
    let minutes = seconds % SECONDS_PER_HOUR / SECONDS_PER_MINUTE;
    let rest = seconds % SECONDS_PER_MINUTE;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{rest:02}")
    } else {
        format!("{minutes}:{rest:02}")
    }
}

pub fn span_label(seconds: u64) -> String {
    let hours = seconds / SECONDS_PER_HOUR;
    let minutes = seconds % SECONDS_PER_HOUR / SECONDS_PER_MINUTE;
    match (hours, minutes) {
        (0, 0) => gettext("< 1 min"),
        (0, minutes) => tr!("{minutes} min", minutes = minutes),
        (hours, 0) => tr!("{hours} h", hours = hours),
        (hours, minutes) => tr!("{hours} h {minutes} min", hours = hours, minutes = minutes),
    }
}

/// "Yesterday, 10:00": the day the message list uses and the clock time; the recording's name
/// when its start is unknown.
pub fn occurrence_label<Tz: TimeZone>(
    occurrence: &Occurrence,
    today: NaiveDate,
    zone: &Tz,
    clock: Clock,
) -> String {
    occurrence.started_at.map_or_else(
        || occurrence.recording_name.clone().unwrap_or_default(),
        |started_at| {
            let local = started_at.with_timezone(zone);
            format!(
                "{}, {}",
                day_label(local.date_naive(), today),
                clock.time(local.time())
            )
        },
    )
}

pub fn time_label<Tz: TimeZone>(time: Option<DateTime<Utc>>, zone: &Tz, clock: Clock) -> String {
    time.map_or_else(
        || "-".to_owned(),
        |time| clock.time(time.with_timezone(zone).time()),
    )
}

/// The turns whose text or speaker holds the search, ignoring case; all of them for none.
pub fn matching_turns(turns: &[TranscriptTurn], query: &str) -> Vec<usize> {
    let needle = query.trim().to_lowercase();
    turns
        .iter()
        .enumerate()
        .filter(|(_, turn)| {
            needle.is_empty()
                || turn.text.to_lowercase().contains(&needle)
                || turn.speaker.to_lowercase().contains(&needle)
        })
        .map(|(index, _)| index)
        .collect()
}

/// The text cut around every hit of the search, `true` for the hits.
pub fn highlight_segments(text: &str, query: &str) -> Vec<(String, bool)> {
    let needle = query.trim().to_lowercase();
    if needle.is_empty() {
        return vec![(text.to_owned(), false)];
    }
    let mut segments = Vec::new();
    let mut plain = String::new();
    let mut rest = text;
    while !rest.is_empty() {
        let hit = rest
            .char_indices()
            .map(|(start, _)| start)
            .find_map(|start| matched_len(&rest[start..], &needle).map(|length| (start, length)));
        match hit {
            Some((start, length)) => {
                plain.push_str(&rest[..start]);
                if !plain.is_empty() {
                    segments.push((std::mem::take(&mut plain), false));
                }
                segments.push((rest[start..start + length].to_owned(), true));
                rest = &rest[start + length..];
            }
            None => {
                plain.push_str(rest);
                rest = "";
            }
        }
    }
    if !plain.is_empty() {
        segments.push((plain, false));
    }
    segments
}

fn matched_len(text: &str, lowered_needle: &str) -> Option<usize> {
    let mut lowered = String::new();
    for (position, character) in text.char_indices() {
        lowered.extend(character.to_lowercase());
        if lowered == lowered_needle {
            return Some(position + character.len_utf8());
        }
        if !lowered_needle.starts_with(&lowered) {
            return None;
        }
    }
    None
}

/// Pango markup of the text with the search's hits marked.
pub fn highlight_markup(text: &str, query: &str) -> String {
    highlight_segments(text, query)
        .into_iter()
        .map(|(segment, hit)| {
            let escaped = crate::markup::escape(&segment);
            if hit {
                format!("<span background=\"#f6d32d\" foreground=\"#000000\">{escaped}</span>")
            } else {
                escaped
            }
        })
        .collect()
}

/// How a Recap download goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveState {
    Saving(u8),
    Saved,
    Failed(String),
}

/// "Download", then "Download - 42%", "Download - Saved" or "Download - Failed, click to
/// retry", as Rusty Teams' Recap buttons.
pub fn download_text(label: &str, state: Option<&SaveState>) -> String {
    match state {
        None => label.to_owned(),
        Some(SaveState::Saving(percent)) => {
            tr!("{label} - {percent}%", label = label, percent = percent)
        }
        Some(SaveState::Saved) => tr!("{label} - Saved", label = label),
        Some(SaveState::Failed(_)) => tr!("{label} - Failed, click to retry", label = label),
    }
}

/// The name a download is offered under: the recording's, with the file type's extension.
pub fn save_name(occurrence: &Occurrence, extension: &str) -> String {
    let stem = occurrence
        .recording_name
        .as_deref()
        .map(|name| {
            name.rsplit_once('.')
                .map_or(name, |(stem, _)| stem)
                .to_owned()
        })
        .unwrap_or_else(|| gettext("Meeting recording"));
    format!("{stem}.{extension}")
}

/// What a meeting chat's cached recording events looked like when its occurrences were listed
/// (`store::Store::recording_events`): a new recording changes it.
pub type RecordingsKey = (u64, Option<DateTime<Utc>>, u64);

/// Values kept per conversation id, at most [`MAX_LISTED_CHATS`]: storing one more drops the
/// entry stored longest ago. Listing a meeting chat's recordings walks its message pages, so it
/// runs once per chat and session until a recording event arrives, as in Rusty Teams.
pub struct Listed<V> {
    entries: VecDeque<(String, V)>,
}

impl<V> Default for Listed<V> {
    fn default() -> Self {
        Listed {
            entries: VecDeque::new(),
        }
    }
}

impl<V> Listed<V> {
    pub fn get(&self, conversation_id: &str) -> Option<&V> {
        self.entries
            .iter()
            .find(|(id, _)| id == conversation_id)
            .map(|(_, value)| value)
    }

    pub fn insert(&mut self, conversation_id: String, value: V) {
        self.entries.retain(|(id, _)| *id != conversation_id);
        if self.entries.len() >= MAX_LISTED_CHATS {
            self.entries.pop_front();
        }
        self.entries.push_back((conversation_id, value));
    }

    pub fn remove(&mut self, conversation_id: &str) {
        self.entries.retain(|(id, _)| id != conversation_id);
    }
}

/// The demo's recordings: the last three Weekly syncs, a week apart, as Rusty Teams' demo has
/// three of its standup. The newest expires late, the older two within the week; the oldest
/// recorded only its sound.
pub mod demo {
    use chatsvc::{
        Attendance, AttendanceRecord, AttendanceReport, AttendanceVisit, Occurrence,
        RecordingDetails, TranscriptTurn,
    };
    use chrono::{DateTime, Duration, Local, NaiveTime, TimeZone, Utc};

    pub const RECAP_CHAT: &str = "demo-chat-sync";
    pub const FILE_BYTES: &[u8] = b"A file from the Conflux demo.\n";
    const ORGANIZER_ID: &str = "demo-me";
    /// The last one was five days ago (its notes came at 10:31), the others a week apart.
    const DAYS_AGO: [i64; 3] = [5, 12, 19];
    const STARTS_AT: (u32, u32) = (10, 0);
    const RECORDING_URL: &str = "https://demo.sharepoint.example/personal/demo/Recordings/sync";
    const SHORT_EXPIRY_DAYS: i64 = 5;
    const LONG_EXPIRY_DAYS: i64 = 58;

    const LINES: [(&str, f64, &str); 7] = [
        (
            "Sam Sample",
            4.0,
            "Thanks for joining. Release status first, then the calendar work.",
        ),
        (
            "Jonas Weber",
            19.0,
            "The release branch is cut. QA starts on Wednesday.",
        ),
        (
            "Mei Lin",
            41.0,
            "The changelog is drafted, I need a second pair of eyes.",
        ),
        ("Tomás Ortega", 63.0, "I can review it this afternoon."),
        (
            "Jonas Weber",
            80.0,
            "Staging still waits for its certificate. Can someone ping IT?",
        ),
        (
            "Sam Sample",
            98.0,
            "I will ping them right after this. Anything else on the release?",
        ),
        (
            "Mei Lin",
            117.0,
            "Notes go in the meeting tab. Thanks all, see you next week.",
        ),
    ];

    fn started_at(days_ago: i64, now: DateTime<Utc>) -> DateTime<Utc> {
        let day = now.with_timezone(&Local).date_naive() - Duration::days(days_ago);
        let time = NaiveTime::from_hms_opt(STARTS_AT.0, STARTS_AT.1, 0).unwrap_or_default();
        Local
            .from_local_datetime(&day.and_time(time))
            .earliest()
            .map_or(now - Duration::days(days_ago), |at| at.with_timezone(&Utc))
    }

    pub fn occurrences(conversation_id: &str, now: DateTime<Utc>) -> Vec<Occurrence> {
        if conversation_id != RECAP_CHAT {
            return Vec::new();
        }
        DAYS_AGO
            .into_iter()
            .enumerate()
            .map(|(index, days_ago)| Occurrence {
                message_id: format!("demo-recap-{index}"),
                started_at: Some(started_at(days_ago, now)),
                recording_url: format!("{RECORDING_URL}-{index}.mp4"),
                recording_name: Some(format!(
                    "Weekly sync-{}-Meeting Recording.mp4",
                    started_at(days_ago, now).format("%Y%m%d")
                )),
                duration_seconds: Some(1620 + index as u64 * 95),
                organizer_id: Some(ORGANIZER_ID.to_owned()),
                audio_only: false,
                file: None,
            })
            .collect()
    }

    pub fn details(occurrence: &Occurrence, now: DateTime<Utc>) -> RecordingDetails {
        let newest = occurrence.message_id.ends_with('0');
        RecordingDetails {
            item_url: occurrence.recording_url.clone(),
            expiry_url: None,
            audio_only: occurrence.message_id.ends_with('2'),
            transcript_only: false,
            duration_seconds: occurrence.duration_seconds,
            expires_at: Some(
                now + Duration::days(if newest {
                    LONG_EXPIRY_DAYS
                } else {
                    SHORT_EXPIRY_DAYS
                }) - Duration::minutes(1),
            ),
            transcript_id: Some("demo-transcript".to_owned()),
        }
    }

    pub fn transcript() -> Vec<TranscriptTurn> {
        LINES
            .iter()
            .map(|(speaker, start_seconds, text)| TranscriptTurn {
                speaker: (*speaker).to_owned(),
                start_seconds: *start_seconds,
                end_seconds: start_seconds + 12.0,
                text: (*text).to_owned(),
            })
            .collect()
    }

    pub fn attendance(occurrence: &Occurrence, now: DateTime<Utc>) -> Attendance {
        let start = occurrence.started_at.unwrap_or(now);
        let at = |minutes| Some(start + Duration::minutes(minutes));
        let record = |name: &str, role: &str, visits: &[(i64, i64)]| {
            let visits: Vec<AttendanceVisit> = visits
                .iter()
                .map(|(joined, left)| AttendanceVisit {
                    joined_at: at(*joined),
                    left_at: at(*left),
                    duration_seconds: ((left - joined) * 60) as u64,
                })
                .collect();
            AttendanceRecord {
                name: name.to_owned(),
                email: format!(
                    "{}@contoso.example",
                    name.split(' ').next().unwrap_or(name).to_lowercase()
                ),
                role: role.to_owned(),
                joined_at: visits.first().and_then(|visit| visit.joined_at),
                left_at: visits.last().and_then(|visit| visit.left_at),
                duration_seconds: visits.iter().map(|visit| visit.duration_seconds).sum(),
                visits,
            }
        };
        Attendance::Report(AttendanceReport {
            started_at: at(0),
            ended_at: at(28),
            people: vec![
                record("Sam Sample", "Organizer", &[(0, 28)]),
                record("Jonas Weber", "Presenter", &[(0, 28)]),
                record("Mei Lin", "Attendee", &[(1, 28)]),
                record("Tomás Ortega", "Attendee", &[(3, 12), (14, 21)]),
            ],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{FixedOffset, MappedLocalTime, NaiveDateTime, NaiveTime};

    fn turn(speaker: &str, text: &str) -> TranscriptTurn {
        TranscriptTurn {
            speaker: speaker.to_owned(),
            start_seconds: 0.,
            end_seconds: 1.,
            text: text.to_owned(),
        }
    }

    fn occurrence(name: Option<&str>) -> Occurrence {
        Occurrence {
            message_id: "1".to_owned(),
            started_at: None,
            recording_url: "https://a.example/x.mp4".to_owned(),
            recording_name: name.map(str::to_owned),
            duration_seconds: None,
            organizer_id: None,
            audio_only: false,
            file: None,
        }
    }

    #[test]
    fn a_recording_line_finds_its_meeting_by_message_id() {
        let demo = demo::occurrences(demo::RECAP_CHAT, Utc::now());
        assert_eq!(occurrence_of(&demo, "demo-recap-0"), Some(0));
        assert_eq!(occurrence_of(&demo, "demo-recap-2"), Some(2));
        assert_eq!(occurrence_of(&demo, "1"), None);
        assert_eq!(occurrence_of(&[], "demo-recap-0"), None);
    }

    #[test]
    fn the_attendance_summary_counts_every_visit() {
        let now = Utc::now();
        let meeting = &demo::occurrences(demo::RECAP_CHAT, now)[0];
        let chatsvc::Attendance::Report(mut report) = demo::attendance(meeting, now) else {
            panic!("the demo has a report");
        };
        let summary = attendance_summary(&report);
        let values: Vec<&str> = summary.iter().map(|(_, value)| value.as_str()).collect();
        // 28, 28, 27 and 9 + 7 minutes.
        assert_eq!(values, ["4", "28 min", "24 min"]);
        report.ended_at = None;
        assert_eq!(attendance_summary(&report).len(), 2);
        assert_eq!(role_label("Presenter"), "Presenter");
        assert_eq!(role_label("Coorganizer"), "Coorganizer");
    }

    #[test]
    fn transcript_only_sessions_show_no_recording_card() {
        let details = |transcript_only| RecordingDetails {
            item_url: String::new(),
            expiry_url: None,
            audio_only: false,
            transcript_only,
            duration_seconds: None,
            expires_at: None,
            transcript_id: None,
        };
        assert!(!shows_recording(Some(&details(true))));
        assert!(shows_recording(Some(&details(false))));
        assert!(shows_recording(None));
    }

    #[test]
    fn expiry_wording_and_urgency() {
        assert_eq!(expiry_label(0), "Expires today");
        assert_eq!(expiry_label(1), "Expires in 1 day");
        assert_eq!(expiry_label(42), "Expires in 42 days");
        assert!(expiry_is_urgent(6));
        assert!(!expiry_is_urgent(7));
    }

    #[test]
    fn clocks_and_spans() {
        assert_eq!(clock_label(1832), "30:32");
        assert_eq!(clock_label(3723), "1:02:03");
        assert_eq!(span_label(20), "< 1 min");
        assert_eq!(span_label(1500), "25 min");
        assert_eq!(span_label(3600), "1 h");
        assert_eq!(span_label(3900), "1 h 5 min");
    }

    #[test]
    fn occurrences_are_named_by_day_and_time() {
        let offset = &FixedOffset::east_opt(3600).unwrap();
        let today = NaiveDate::from_ymd_opt(2026, 12, 15).unwrap();
        let mut named = occurrence(Some("Sync.mp4"));
        assert_eq!(
            occurrence_label(&named, today, offset, Clock::Hours24),
            "Sync.mp4"
        );
        named.started_at = "2026-12-14T09:00:00Z".parse().ok();
        assert_eq!(
            occurrence_label(&named, today, offset, Clock::Hours24),
            "Yesterday, 10:00"
        );
        assert_eq!(
            time_label(named.started_at, offset, Clock::Hours24),
            "10:00"
        );
        assert_eq!(
            time_label(named.started_at, offset, Clock::Hours12),
            "10:00\u{a0}AM"
        );
        assert_eq!(time_label(None, offset, Clock::Hours24), "-");
    }

    /// One hour ahead of UTC, two until summer time ended on 25 October 2026 at 01:00 UTC.
    #[derive(Clone)]
    struct Berlin;

    impl TimeZone for Berlin {
        type Offset = FixedOffset;

        fn from_offset(_: &FixedOffset) -> Berlin {
            Berlin
        }

        fn offset_from_local_date(&self, date: &NaiveDate) -> MappedLocalTime<FixedOffset> {
            self.offset_from_local_datetime(&date.and_time(NaiveTime::MIN))
        }

        fn offset_from_local_datetime(&self, at: &NaiveDateTime) -> MappedLocalTime<FixedOffset> {
            MappedLocalTime::Single(self.offset_from_utc_datetime(at))
        }

        fn offset_from_utc_date(&self, date: &NaiveDate) -> FixedOffset {
            self.offset_from_utc_datetime(&date.and_time(NaiveTime::MIN))
        }

        fn offset_from_utc_datetime(&self, at: &NaiveDateTime) -> FixedOffset {
            let change: DateTime<Utc> = "2026-10-25T01:00:00Z".parse().unwrap();
            let hours = if *at < change.naive_utc() { 2 } else { 1 };
            FixedOffset::east_opt(hours * 3600).unwrap()
        }
    }

    #[test]
    fn a_meeting_before_the_clocks_changed_keeps_its_time() {
        let mut meeting = occurrence(None);
        let today = NaiveDate::from_ymd_opt(2026, 10, 27).unwrap();
        meeting.started_at = "2026-10-23T08:00:00Z".parse().ok();
        assert_eq!(
            occurrence_label(&meeting, today, &Berlin, Clock::Hours24),
            "Friday, 10:00"
        );
        assert_eq!(
            time_label(meeting.started_at, &Berlin, Clock::Hours24),
            "10:00"
        );
        meeting.started_at = "2026-10-26T09:00:00Z".parse().ok();
        assert_eq!(
            occurrence_label(&meeting, today, &Berlin, Clock::Hours24),
            "Yesterday, 10:00"
        );
    }

    #[test]
    fn search_matches_text_and_speaker_ignoring_case() {
        let turns = [
            turn("Alex", "Ship it"),
            turn("Sam", "Later"),
            turn("Sam", "SHIP?"),
        ];
        assert_eq!(matching_turns(&turns, ""), vec![0, 1, 2]);
        assert_eq!(matching_turns(&turns, " ship "), vec![0, 2]);
        assert_eq!(matching_turns(&turns, "sam"), vec![1, 2]);
        assert!(matching_turns(&turns, "zzz").is_empty());
    }

    #[test]
    fn highlight_splits_around_every_hit() {
        assert_eq!(
            highlight_segments("Ship it, ship", "SHIP"),
            vec![
                ("Ship".to_owned(), true),
                (" it, ".to_owned(), false),
                ("ship".to_owned(), true),
            ]
        );
        assert_eq!(
            highlight_segments("nothing", "x"),
            vec![("nothing".to_owned(), false)]
        );
        assert_eq!(highlight_segments("a", ""), vec![("a".to_owned(), false)]);
    }

    #[test]
    fn highlight_markup_escapes_the_text() {
        assert_eq!(
            highlight_markup("R&D <ship>", "ship"),
            "R&amp;D &lt;<span background=\"#f6d32d\" foreground=\"#000000\">ship</span>&gt;"
        );
    }

    #[test]
    fn download_buttons_say_how_it_goes() {
        assert_eq!(download_text("Download .vtt", None), "Download .vtt");
        assert_eq!(
            download_text("Download", Some(&SaveState::Saving(42))),
            "Download - 42%"
        );
        assert_eq!(
            download_text("Download", Some(&SaveState::Saved)),
            "Download - Saved"
        );
        assert_eq!(
            download_text("Download", Some(&SaveState::Failed("gone".to_owned()))),
            "Download - Failed, click to retry"
        );
    }

    #[test]
    fn save_names_keep_the_recording_stem() {
        let named = occurrence(Some("Weekly sync-20260302-Meeting Recording.mp4"));
        assert_eq!(
            save_name(&named, "vtt"),
            "Weekly sync-20260302-Meeting Recording.vtt"
        );
        assert_eq!(
            save_name(&occurrence(None), "docx"),
            "Meeting recording.docx"
        );
    }

    #[test]
    fn the_listing_cache_keeps_the_chats_listed_last() {
        let mut listed = Listed::default();
        for index in 0..=MAX_LISTED_CHATS {
            listed.insert(format!("chat-{index}"), index);
        }
        assert_eq!(listed.entries.len(), MAX_LISTED_CHATS);
        assert_eq!(listed.get("chat-0"), None);
        assert_eq!(listed.get("chat-1"), Some(&1));
        // Listing a chat again makes it the newest entry, so it outlives the ones listed before.
        listed.insert("chat-1".to_owned(), 100);
        listed.insert("another".to_owned(), 0);
        assert_eq!(listed.entries.len(), MAX_LISTED_CHATS);
        assert_eq!(listed.get("chat-1"), Some(&100));
        assert_eq!(listed.get("chat-2"), None);
        listed.remove("chat-1");
        assert_eq!(listed.get("chat-1"), None);
    }

    #[test]
    fn the_demo_has_three_weekly_recordings_in_its_meeting_chat_only() {
        let now = Utc::now();
        assert!(demo::occurrences("demo-chat-priya", now).is_empty());
        let found = demo::occurrences(demo::RECAP_CHAT, now);
        assert_eq!(found.len(), 3);
        assert!(
            found
                .windows(2)
                .all(|pair| pair[0].started_at > pair[1].started_at)
        );
        let days = |occurrence: &Occurrence| {
            let expires_at = demo::details(occurrence, now).expires_at.unwrap();
            chatsvc::days_until_expiry(expires_at, now)
        };
        assert!(!expiry_is_urgent(days(&found[0])));
        assert!(expiry_is_urgent(days(&found[1])));
        assert!(demo::details(&found[2], now).audio_only);
        assert_eq!(demo::transcript().len(), 7);
    }
}
