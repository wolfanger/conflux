//! Live captions and the meeting's live transcript, without GTK. After Rusty Teams:
//! `note_caption`, `visible_captions` and the spoken language in
//! `crates/app-call-model/src/model.rs`, the transcript in `transcript.rs` there, and the texts of
//! `crates/app/src/views/call_organizer.rs` and `call_transcript.rs`.

use crate::i18n::gettext;
use std::time::{Duration, Instant};

use calling::{CaptionEntry, CaptionState};

/// A caption line stays this long after its last word, as in Rusty Teams.
pub const SHOWN: Duration = Duration::from_secs(4);
/// The last second of that it fades out.
const FADE: Duration = Duration::from_secs(1);
/// The band shows the two newest lines.
const LINES: usize = 2;
/// A growing partial result updates its entry while it is among the newest ones.
const RECENT_WINDOW: usize = 16;

pub fn turn_on() -> String {
    gettext("Turn On Live Captions")
}

pub fn turn_off() -> String {
    gettext("Turn Off Live Captions")
}

pub fn starting() -> String {
    gettext("Starting live captions…")
}

pub fn failed() -> String {
    gettext("Live captions could not start")
}

pub fn transcript_empty() -> String {
    gettext("Nothing said yet. Spoken words appear here.")
}

pub fn no_match() -> String {
    gettext("No entry matches the search.")
}

fn someone() -> String {
    gettext("Someone")
}

/// One line of the band: what someone is saying, partial results replacing it as they grow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptionLine {
    pub id: String,
    pub speaker: String,
    pub text: String,
    /// When its newest words came.
    pub at: Instant,
}

/// One utterance in the transcript, at its time since the call connected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptEntry {
    pub id: String,
    pub speaker: String,
    pub text: String,
    pub offset: Duration,
}

/// The call's captions: on or off, the band's lines, the whole transcript since they first came
/// on, and the spoken language picked.
#[derive(Debug, Clone)]
pub struct Captions {
    pub state: CaptionState,
    lines: Vec<CaptionLine>,
    transcript: Vec<TranscriptEntry>,
    /// The spoken language picked (a tag of `calling::SPOKEN_LANGUAGES`).
    pub language: Option<String>,
    /// Picked but not sent yet: it goes once the captions are on.
    language_pending: bool,
}

impl Default for Captions {
    fn default() -> Self {
        Captions {
            state: CaptionState::Off,
            lines: Vec::new(),
            transcript: Vec::new(),
            language: None,
            language_pending: false,
        }
    }
}

impl Captions {
    pub fn set_state(&mut self, state: CaptionState) {
        if state != CaptionState::On {
            self.lines.clear();
        }
        self.state = state;
    }

    /// Asked for or running: the menu offers to turn them off.
    pub fn on(&self) -> bool {
        matches!(self.state, CaptionState::Starting | CaptionState::On)
    }

    /// A caption from the engine, `at` when it came, `since` when the call connected. Returns
    /// the place of its transcript entry; nothing while the captions are off.
    pub fn note(
        &mut self,
        entry: CaptionEntry,
        at: Instant,
        since: Option<Instant>,
    ) -> Option<usize> {
        if self.state == CaptionState::Off {
            return None;
        }
        let speaker = if entry.display_name.trim().is_empty() {
            someone()
        } else {
            entry.display_name
        };
        let offset = since.map_or(Duration::ZERO, |since| at.saturating_duration_since(since));
        let place = self.note_transcript(TranscriptEntry {
            id: entry.id.clone(),
            speaker: speaker.clone(),
            text: entry.text.clone(),
            offset,
        });
        let line = CaptionLine {
            id: entry.id,
            speaker,
            text: entry.text,
            at,
        };
        match self.lines.last_mut() {
            Some(last) if last.id == line.id => *last = line,
            _ => self.lines.push(line),
        }
        let surplus = self.lines.len().saturating_sub(LINES);
        self.lines.drain(..surplus);
        Some(place)
    }

    /// A growing partial result updates its entry and keeps its time and place.
    fn note_transcript(&mut self, entry: TranscriptEntry) -> usize {
        let start = self.transcript.len().saturating_sub(RECENT_WINDOW);
        let known = self.transcript[start..]
            .iter()
            .rposition(|existing| existing.id == entry.id);
        match known {
            Some(position) => {
                let existing = &mut self.transcript[start + position];
                existing.speaker = entry.speaker;
                existing.text = entry.text;
                start + position
            }
            None => {
                self.transcript.push(entry);
                self.transcript.len() - 1
            }
        }
    }

    /// The lines the band shows `now`, with their opacity: fading out in their last second.
    pub fn visible(&self, now: Instant) -> Vec<(&CaptionLine, f64)> {
        self.lines
            .iter()
            .filter_map(|line| {
                let age = now.saturating_duration_since(line.at);
                let left = SHOWN.checked_sub(age).filter(|left| !left.is_zero())?;
                let opacity = (left.as_secs_f64() / FADE.as_secs_f64()).min(1.);
                Some((line, opacity))
            })
            .collect()
    }

    pub fn transcript(&self) -> &[TranscriptEntry] {
        &self.transcript
    }

    pub fn choose_language(&mut self, tag: &str) {
        self.language = Some(tag.to_owned());
        self.language_pending = true;
    }

    /// The language picked, once, when the captions are on to take it.
    pub fn take_ready_language(&mut self) -> Option<String> {
        if self.language_pending && self.state == CaptionState::On {
            self.language_pending = false;
            return self.language.clone();
        }
        None
    }
}

/// The transcript search: the text or the speaker holds what was typed, ignoring case.
pub fn matches(entry: &TranscriptEntry, query: &str) -> bool {
    let needle = query.trim().to_lowercase();
    needle.is_empty()
        || entry.text.to_lowercase().contains(&needle)
        || entry.speaker.to_lowercase().contains(&needle)
}

/// Minutes and seconds since the call connected: `01:15`, `75:03`.
pub fn clock_label(offset: Duration) -> String {
    let seconds = offset.as_secs();
    format!("{:02}:{:02}", seconds / 60, seconds % 60)
}

/// A language of `calling::SPOKEN_LANGUAGES` by its tag, translated; another tag keeps the
/// engine's name.
pub fn language_name(tag: &str, name: &str) -> String {
    match tag {
        "en-US" => gettext("English (US)"),
        "en-GB" => gettext("English (UK)"),
        "de-DE" => gettext("German"),
        "fr-FR" => gettext("French"),
        "es-ES" => gettext("Spanish"),
        "it-IT" => gettext("Italian"),
        "nl-NL" => gettext("Dutch"),
        "pt-BR" => gettext("Portuguese (Brazil)"),
        "ja-JP" => gettext("Japanese"),
        "zh-CN" => gettext("Chinese (Simplified)"),
        "sv-SE" => gettext("Swedish"),
        "pl-PL" => gettext("Polish"),
        _ => name.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn untranslated_language_names_are_the_engines() {
        for (tag, name) in calling::SPOKEN_LANGUAGES {
            assert_eq!(language_name(tag, name), name);
        }
    }

    fn caption(id: &str, speaker: &str, text: &str, is_final: bool) -> CaptionEntry {
        CaptionEntry {
            id: id.into(),
            user_id: "u".into(),
            display_name: speaker.into(),
            text: text.into(),
            is_final,
        }
    }

    fn on() -> Captions {
        let mut captions = Captions::default();
        captions.set_state(CaptionState::On);
        captions
    }

    fn texts(captions: &Captions, now: Instant) -> Vec<String> {
        captions
            .visible(now)
            .into_iter()
            .map(|(line, _)| format!("{}: {}", line.speaker, line.text))
            .collect()
    }

    #[test]
    fn nothing_is_noted_while_the_captions_are_off() {
        let mut captions = Captions::default();
        let now = Instant::now();
        assert_eq!(
            captions.note(caption("1", "Ana", "Hi", true), now, None),
            None
        );
        assert!(captions.visible(now).is_empty() && captions.transcript().is_empty());
    }

    #[test]
    fn partials_grow_their_line_and_the_band_keeps_the_two_newest() {
        let mut captions = on();
        let start = Instant::now();
        let second = Duration::from_secs(1);
        captions.note(caption("1", "Ana", "Hello", false), start, None);
        captions.note(caption("1", "Ana", "Hello there", true), start, None);
        assert_eq!(texts(&captions, start), ["Ana: Hello there"]);
        captions.note(caption("2", "", "Next", false), start + second, None);
        captions.note(caption("3", "Bo", "Third", false), start + second * 2, None);
        assert_eq!(
            texts(&captions, start + second * 2),
            ["Someone: Next", "Bo: Third"]
        );
    }

    #[test]
    fn a_line_stays_four_seconds_after_its_last_words_and_fades_in_the_last_one() {
        let mut captions = on();
        let start = Instant::now();
        captions.note(caption("1", "Ana", "Hello", false), start, None);
        let later = start + Duration::from_secs(2);
        captions.note(caption("1", "Ana", "Hello there", true), later, None);
        assert_eq!(captions.visible(later + Duration::from_secs(3))[0].1, 1.);
        let fading = captions.visible(later + Duration::from_millis(3500))[0].1;
        assert!((fading - 0.5).abs() < 1e-9);
        assert!(captions.visible(later + SHOWN).is_empty());
    }

    #[test]
    fn turning_off_clears_the_band_but_keeps_the_transcript() {
        let mut captions = on();
        let now = Instant::now();
        captions.note(caption("1", "Ana", "One", true), now, None);
        captions.set_state(CaptionState::Off);
        assert!(captions.visible(now).is_empty() && !captions.on());
        assert_eq!(captions.transcript().len(), 1);
        captions.set_state(CaptionState::Starting);
        assert!(captions.on());
    }

    #[test]
    fn the_transcript_keeps_every_utterance_at_its_time_since_the_call_connected() {
        let mut captions = on();
        let since = Instant::now();
        let at = |seconds| since + Duration::from_secs(seconds);
        assert_eq!(
            captions.note(caption("1", "Ana", "One", true), at(5), Some(since)),
            Some(0)
        );
        captions.note(caption("2", "Bo", "Two", false), at(65), Some(since));
        assert_eq!(
            captions.note(caption("2", "Bo", "Two too", true), at(68), Some(since)),
            Some(1),
            "a growing partial updates its entry"
        );
        captions.note(caption("3", "Ana", "Three", true), at(70), Some(since));
        let transcript = captions.transcript();
        assert_eq!(transcript.len(), 3);
        assert_eq!(transcript[1].text, "Two too");
        assert_eq!(transcript[1].offset, Duration::from_secs(65));
        assert_eq!(clock_label(transcript[1].offset), "01:05");
    }

    #[test]
    fn an_old_id_far_back_is_a_new_entry() {
        let mut captions = on();
        let now = Instant::now();
        captions.note(caption("a", "Ana", "first", true), now, None);
        for index in 0..RECENT_WINDOW {
            captions.note(
                caption(&format!("x{index}"), "Bo", "filler", true),
                now,
                None,
            );
        }
        assert_eq!(
            captions.note(caption("a", "Ana", "again", true), now, None),
            Some(RECENT_WINDOW + 1)
        );
        assert_eq!(captions.transcript()[0].text, "first");
    }

    #[test]
    fn the_search_matches_text_and_speaker_ignoring_case() {
        let entry = TranscriptEntry {
            id: "1".into(),
            speaker: "Ana Example".into(),
            text: "The build is green".into(),
            offset: Duration::ZERO,
        };
        assert!(matches(&entry, "BUILD"));
        assert!(matches(&entry, " ana "));
        assert!(matches(&entry, "   "));
        assert!(!matches(&entry, "red"));
    }

    #[test]
    fn the_clock_counts_minutes_and_seconds() {
        assert_eq!(clock_label(Duration::from_secs(5)), "00:05");
        assert_eq!(clock_label(Duration::from_secs(4_503)), "75:03");
    }

    #[test]
    fn a_spoken_language_picked_early_goes_once_the_captions_are_on() {
        let mut captions = Captions::default();
        captions.choose_language("de-DE");
        captions.set_state(CaptionState::Starting);
        assert_eq!(captions.take_ready_language(), None);
        captions.set_state(CaptionState::On);
        assert_eq!(captions.take_ready_language().as_deref(), Some("de-DE"));
        assert_eq!(captions.take_ready_language(), None);
        captions.choose_language("fr-FR");
        assert_eq!(captions.take_ready_language().as_deref(), Some("fr-FR"));
    }
}
