//! Marks on messages: the ones you saved, which only you see, and the ones pinned for everyone in
//! a chat or channel. Teams keeps both; what it last said is held here while Conflux runs.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use store::{MessageRecord, Store};
use teams_core::{PinnedMessage, SavedMessage};

use super::{Backend, Event, emit};
use crate::i18n::gettext;

/// How long Teams' list may still miss a change made here: it is a feed, as the reminders' is
/// (Rusty Teams' `FEED_SETTLE`).
const SETTLE: Duration = Duration::from_secs(30);

/// How long a failed pin waits for what is pinned now.
const RECHECK: Duration = Duration::from_secs(10);

/// How often the pinned messages are read again when something was pinned here meanwhile.
const PIN_READS: usize = 3;

/// How long a fetched message counts as current: the cache does not follow its edits.
const FETCHED_AGE: Duration = Duration::from_secs(600);

/// The most messages a chat can have pinned (Teams' `maxNumberOfMultiplePinnedMessages`).
pub const MAX_PINNED: usize = 10;

type Key = (String, String);
pub type SharedMarks = Arc<Mutex<Marks>>;

/// A message saved here, or no longer.
struct Change {
    entry: SavedMessage,
    saved: bool,
    at: Instant,
}

#[derive(Default)]
pub struct Marks {
    /// Newest first; `None` until Teams' list was read.
    saved: Option<Vec<SavedMessage>>,
    /// What was saved or unsaved here lately.
    changes: Vec<Change>,
    /// By conversation, in Teams' order: a chat's newest first.
    pins: HashMap<String, Vec<PinnedMessage>>,
    /// Counts the changes made here, to tell an older answer of Teams.
    pin_changes: u64,
    /// Counts the reads of pinned messages, and the last one that was taken, by conversation.
    pin_reads: u64,
    pins_taken: HashMap<String, u64>,
    /// Pinned messages the cache does not hold, and when they were fetched.
    fetched: HashMap<Key, (Instant, MessageRecord)>,
}

fn is(entry: &SavedMessage, conversation_id: &str, message_id: &str) -> bool {
    entry.conversation_id == conversation_id && entry.message_id == message_id
}

fn set(list: &mut Vec<SavedMessage>, entry: &SavedMessage, saved: bool) {
    let listed = list
        .iter()
        .position(|one| is(one, &entry.conversation_id, &entry.message_id));
    match (listed, saved) {
        (None, true) => list.push(entry.clone()),
        (Some(index), false) => {
            list.remove(index);
        }
        _ => {}
    }
    list.sort_by_key(|one| std::cmp::Reverse(one.saved_at));
}

impl Marks {
    fn change_saved(&mut self, entry: SavedMessage, saved: bool, at: Instant) {
        if let Some(list) = &mut self.saved {
            set(list, &entry, saved);
        }
        let (conversation, message) = (&entry.conversation_id, &entry.message_id);
        self.changes
            .retain(|change| !is(&change.entry, conversation, message));
        self.changes.push(Change { entry, saved, at });
    }

    /// Teams' list, asked for at `asked`, with the changes it may not have yet.
    fn take_saved(&mut self, mut list: Vec<SavedMessage>, asked: Instant) {
        self.changes.retain(|change| change.at + SETTLE > asked);
        for change in &self.changes {
            set(&mut list, &change.entry, change.saved);
        }
        self.saved = Some(list);
    }

    /// Takes what Teams said is pinned, unless a read started after this one was taken already.
    /// Whether that changed anything; none when it was too old.
    fn take_pins(
        &mut self,
        conversation_id: &str,
        read: u64,
        pins: &[PinnedMessage],
    ) -> Option<bool> {
        let taken = self
            .pins_taken
            .entry(conversation_id.to_owned())
            .or_default();
        if *taken > read {
            return None;
        }
        *taken = read;
        let last = self.pins.insert(conversation_id.to_owned(), pins.to_vec());
        Some(last.unwrap_or_default() != pins)
    }

    fn change_pin(&mut self, conversation_id: &str, message_id: &str, pinned: bool) {
        self.pin_changes += 1;
        let pins = self.pins.entry(conversation_id.to_owned()).or_default();
        let known = pins.iter().any(|pin| pin.message_id == message_id);
        if !pinned {
            pins.retain(|pin| pin.message_id != message_id);
        } else if !known {
            pins.insert(
                0,
                PinnedMessage {
                    message_id: message_id.to_owned(),
                    pinned_at: Some(Utc::now()),
                    parent_id: None,
                },
            );
        }
    }

    /// The demo has nobody to ask: what it starts with.
    pub fn demo(
        saved: Vec<SavedMessage>,
        pins: HashMap<String, Vec<PinnedMessage>>,
    ) -> SharedMarks {
        Arc::new(Mutex::new(Marks {
            saved: Some(saved),
            pins,
            ..Marks::default()
        }))
    }
}

/// The entry of a message that is saved now. `channel`: it knows the post the message is under.
pub fn entry(
    record: &MessageRecord,
    channel: bool,
    preview: String,
    at: DateTime<Utc>,
) -> SavedMessage {
    let root = record.reply_to_id.clone().filter(|_| channel);
    SavedMessage {
        conversation_id: record.conversation_id.clone(),
        message_id: record.message_id.clone(),
        root_id: root.unwrap_or_else(|| record.message_id.clone()),
        author_id: record.sender_id.clone(),
        author_name: record.sender_name.clone(),
        preview,
        saved_at: at,
        topic: None,
    }
}

fn cached(store: &Store, conversation_id: &str, message_id: &str) -> Option<MessageRecord> {
    store
        .messages_by_id(conversation_id, &[message_id.to_owned()])
        .ok()?
        .remove(message_id)
}

fn unconfirmed() -> String {
    gettext("The change could not be confirmed.")
}

/// Errors are for the log and hold no ids.
impl Backend {
    fn marks(&self) -> MutexGuard<'_, Marks> {
        self.marks.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The saved messages, newest first; `None` until Teams' list was read.
    pub fn saved_messages(&self) -> Option<Vec<SavedMessage>> {
        self.marks().saved.clone()
    }

    pub fn saved_message(&self, conversation_id: &str, message_id: &str) -> Option<SavedMessage> {
        let marks = self.marks();
        let find = |list: &Vec<SavedMessage>| {
            list.iter()
                .find(|one| is(one, conversation_id, message_id))
                .cloned()
        };
        marks.saved.as_ref().and_then(find)
    }

    pub async fn set_saved(&self, entry: SavedMessage, saved: bool) -> Result<(), String> {
        if !self.demo {
            let engine = self.live_engine()?;
            let entry = entry.clone();
            crate::runtime::run(async move {
                let root = (entry.root_id != entry.message_id).then_some(entry.root_id.as_str());
                engine
                    .set_saved(&entry.conversation_id, &entry.message_id, root, saved)
                    .await
                    .map_err(|error| super::live::logged_reason(&error))
            })
            .await
            .unwrap_or_else(|| Err(unconfirmed()))?;
        }
        self.marks().change_saved(entry, saved, Instant::now());
        emit(&self.events, Event::MarksChanged);
        Ok(())
    }

    /// Reads Teams' list of saved messages.
    pub async fn sync_saved(&self) -> Result<(), String> {
        if self.demo {
            return Ok(());
        }
        let engine = self.live_engine()?;
        let asked = Instant::now();
        let list = crate::runtime::run(async move {
            match engine.list_saved().await {
                // Teams may make the list only with the first message, as it does for reminders.
                Err(error) if error.is_missing_thread() => Ok(Vec::new()),
                answer => answer.map_err(|error| super::live::logged_reason(&error)),
            }
        })
        .await
        .unwrap_or_else(|| Err(unconfirmed()))?;
        self.marks().take_saved(list, asked);
        emit(&self.events, Event::MarksChanged);
        Ok(())
    }

    /// What is pinned in a conversation, in Teams' order, as last read.
    pub fn pinned_messages(&self, conversation_id: &str) -> Vec<PinnedMessage> {
        let marks = self.marks();
        marks.pins.get(conversation_id).cloned().unwrap_or_default()
    }

    /// A pinned message: from the cache, or as it was fetched for its bar.
    pub fn pinned_message(&self, conversation_id: &str, message_id: &str) -> Option<MessageRecord> {
        cached(&self.store, conversation_id, message_id).or_else(|| {
            let key = (conversation_id.to_owned(), message_id.to_owned());
            let marks = self.marks();
            marks.fetched.get(&key).map(|(_, record)| record.clone())
        })
    }

    fn has_fetched(&self, conversation_id: &str, message_id: &str) -> bool {
        let key = (conversation_id.to_owned(), message_id.to_owned());
        let marks = self.marks();
        let fetched = marks.fetched.get(&key);
        fetched.is_some_and(|(at, _)| at.elapsed() < FETCHED_AGE)
    }

    /// Pins a message for everyone in its conversation, or unpins it.
    pub async fn set_pinned(
        &self,
        conversation_id: &str,
        message_id: &str,
        pinned: bool,
    ) -> Result<(), String> {
        if !self.demo {
            let engine = self.live_engine()?;
            let pins = self.pinned_messages(conversation_id);
            let folder = pins
                .into_iter()
                .find(|pin| pin.message_id == message_id)
                .and_then(|pin| pin.parent_id);
            let (chat, message) = (conversation_id.to_owned(), message_id.to_owned());
            crate::runtime::run(async move {
                let answer = if pinned {
                    engine.pin_message(&chat, &message).await
                } else {
                    engine
                        .unpin_message(&chat, &message, folder.as_deref())
                        .await
                };
                let Err(error) = answer else {
                    return Ok(());
                };
                // Teams may have made the change although its answer got lost.
                let now = tokio::time::timeout(RECHECK, engine.pinbar(&chat)).await;
                let made = now.is_ok_and(|bar| {
                    bar.is_ok_and(|bar| {
                        bar.messages.iter().any(|pin| pin.message_id == message) == pinned
                    })
                });
                if made {
                    Ok(())
                } else {
                    Err(super::live::logged_reason(&error))
                }
            })
            .await
            .unwrap_or_else(|| Err(unconfirmed()))?;
        }
        self.marks().change_pin(conversation_id, message_id, pinned);
        emit(&self.events, Event::MarksChanged);
        Ok(())
    }

    /// Reads what is pinned in a conversation, and the pinned messages the cache lacks.
    pub async fn sync_pins(&self, conversation_id: &str) -> Result<(), String> {
        if self.demo {
            return Ok(());
        }
        let engine = self.live_engine()?;
        let mut pins = Vec::new();
        for _ in 0..PIN_READS {
            let (before, read) = {
                let mut marks = self.marks();
                marks.pin_reads += 1;
                (marks.pin_changes, marks.pin_reads)
            };
            let (engine, chat) = (engine.clone(), conversation_id.to_owned());
            pins = crate::runtime::run(async move {
                let bar = engine.pinbar(&chat).await;
                bar.map(|bar| bar.messages)
                    .map_err(|error| super::live::logged_reason(&error))
            })
            .await
            .unwrap_or_else(|| Err(unconfirmed()))?;
            let mut marks = self.marks();
            // Pinned here meanwhile: this answer may not know it.
            if marks.pin_changes != before {
                continue;
            }
            let taken = marks.take_pins(conversation_id, read, &pins);
            drop(marks);
            match taken {
                Some(true) => emit(&self.events, Event::MarksChanged),
                Some(false) => {}
                None => return Ok(()),
            }
            break;
        }
        // A channel's post is fetched with its replies, once it is opened.
        if self.store.chat(conversation_id).ok().flatten().is_none() {
            return Ok(());
        }
        let missing: Vec<String> = pins
            .into_iter()
            .map(|pin| pin.message_id)
            .filter(|id| {
                cached(&self.store, conversation_id, id).is_none()
                    && !self.has_fetched(conversation_id, id)
            })
            .collect();
        if missing.is_empty() {
            return Ok(());
        }
        let chat = conversation_id.to_owned();
        let fetched = crate::runtime::run(async move {
            let mut fetched = Vec::new();
            for id in missing {
                match engine.fetch_chat_message(&chat, &id).await {
                    Ok(record) => fetched.extend(record.map(|record| ((chat.clone(), id), record))),
                    Err(error) => log::info!(
                        "pinned message not read: {}",
                        super::live::logged_reason(&error)
                    ),
                }
            }
            fetched
        })
        .await
        .unwrap_or_default();
        if !fetched.is_empty() {
            let now = Instant::now();
            let fetched = fetched
                .into_iter()
                .map(|(key, record)| (key, (now, record)));
            self.marks().fetched.extend(fetched);
            emit(&self.events, Event::MarksChanged);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved(id: &str, minute: i64) -> SavedMessage {
        SavedMessage {
            conversation_id: "19:a@thread.v2".into(),
            message_id: id.into(),
            root_id: id.into(),
            author_id: None,
            author_name: None,
            preview: String::new(),
            saved_at: DateTime::from_timestamp(minute * 60, 0).unwrap(),
            topic: None,
        }
    }

    fn ids(marks: &Marks) -> Vec<&str> {
        let list = marks.saved.as_deref().unwrap_or_default();
        list.iter().map(|one| one.message_id.as_str()).collect()
    }

    #[test]
    fn a_list_that_lags_behind_does_not_undo_a_change_made_here() {
        let mut marks = Marks::default();
        let start = Instant::now();
        marks.take_saved(vec![saved("2", 2), saved("1", 1)], start);
        marks.change_saved(saved("3", 3), true, start);
        marks.change_saved(saved("1", 1), false, start);
        assert_eq!(ids(&marks), ["3", "2"]);
        // Teams' feed has neither yet.
        let soon = start + Duration::from_secs(5);
        marks.take_saved(vec![saved("2", 2), saved("1", 1)], soon);
        assert_eq!(ids(&marks), ["3", "2"]);
        // Later it counts alone: another device saved 1 again and unsaved 3.
        marks.take_saved(vec![saved("2", 2), saved("1", 1)], start + SETTLE);
        assert_eq!(ids(&marks), ["2", "1"]);
    }

    #[test]
    fn a_message_saved_before_the_list_was_read_is_in_it() {
        let mut marks = Marks::default();
        let start = Instant::now();
        marks.change_saved(saved("3", 3), true, start);
        assert!(marks.saved.is_none(), "the list is still unknown");
        marks.take_saved(vec![saved("1", 1)], start);
        assert_eq!(ids(&marks), ["3", "1"]);
        // Saved and unsaved again: the last change counts.
        marks.change_saved(saved("3", 3), false, start);
        marks.take_saved(vec![saved("3", 3), saved("1", 1)], start);
        assert_eq!(ids(&marks), ["1"]);
    }

    #[test]
    fn the_newest_pin_is_first_and_pinning_twice_keeps_one() {
        let mut marks = Marks::default();
        for id in ["1", "2", "1"] {
            marks.change_pin("chat", id, true);
        }
        let pins = |marks: &Marks| -> Vec<String> {
            let pins = marks.pins["chat"].iter();
            pins.map(|pin| pin.message_id.clone()).collect()
        };
        assert_eq!(pins(&marks), ["2", "1"]);
        marks.change_pin("chat", "2", false);
        assert_eq!(pins(&marks), ["1"]);
    }

    #[test]
    fn an_answer_of_an_older_read_does_not_replace_a_newer_one() {
        let pin = |id: &str| PinnedMessage {
            message_id: id.into(),
            pinned_at: None,
            parent_id: None,
        };
        let mut marks = Marks::default();
        assert_eq!(marks.take_pins("chat", 2, &[pin("2")]), Some(true));
        assert_eq!(marks.take_pins("chat", 1, &[pin("1")]), None);
        assert_eq!(marks.pins["chat"], [pin("2")]);
        assert_eq!(marks.take_pins("other", 1, &[pin("1")]), Some(true));
        assert_eq!(marks.take_pins("chat", 3, &[pin("2")]), Some(false));
    }

    #[test]
    fn only_a_channel_reply_is_saved_under_another_message() {
        let reply = MessageRecord {
            message_id: "2".into(),
            reply_to_id: Some("1".into()),
            ..MessageRecord::default()
        };
        let root = |channel| entry(&reply, channel, String::new(), Utc::now()).root_id;
        assert_eq!((root(true), root(false)), ("1".into(), "2".into()));
    }
}
