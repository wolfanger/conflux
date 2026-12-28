//! How far back a chat shows its cached messages. After a long time away only the newest pages
//! are read, and what was cached before lies behind a gap: it stays hidden until older pages
//! reach it, as in Rusty Teams (`load_records` with `without_islands`, #1380). Shown at once it
//! would look as if nothing had been said in between.

use chrono::{DateTime, Utc};
use store::Store;

/// Where the gap of a chat ends: messages before it are not shown yet. `None` when the history
/// is read without one, also once its start is read.
pub fn gap(store: &Store, chat_id: &str) -> Option<DateTime<Utc>> {
    let state = store.sync_state(chat_id).ok().flatten()?;
    state.oldest_loaded.filter(|_| state.has_more)
}

/// Whether the cache holds this message, but behind the chat's gap.
pub fn hides(store: &Store, chat_id: &str, message_id: &str) -> bool {
    let gap = gap(store, chat_id);
    let found = store.messages_by_id(chat_id, &[message_id.to_owned()]);
    let records: Vec<_> = found.unwrap_or_default().into_values().collect();
    !records.is_empty() && teams_core::without_islands(records, gap).is_empty()
}

#[cfg(test)]
mod tests {
    use store::{MessageRecord, SyncState};

    use super::*;

    const CHAT: &str = "19:group@thread.v2";

    fn at(minute: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_790_000_000 + minute * 60, 0).unwrap()
    }

    /// A work chat as the engine leaves it: the paging state beside its messages.
    fn work_chat(minutes: impl IntoIterator<Item = i64>, state: SyncState) -> Store {
        let store = Store::open_in_memory().unwrap();
        let records: Vec<MessageRecord> = minutes
            .into_iter()
            .map(|minute| MessageRecord {
                conversation_id: CHAT.to_owned(),
                message_id: minute.to_string(),
                created_at: at(minute),
                ..MessageRecord::default()
            })
            .collect();
        store.upsert_messages(&records).unwrap();
        store
            .update_sync_state(CHAT, |latest| *latest = state)
            .unwrap();
        store
    }

    fn shown(store: &Store) -> Vec<String> {
        let records = store.messages(CHAT, None, 60).unwrap();
        teams_core::without_islands(records, gap(store, CHAT))
            .into_iter()
            .map(|record| record.message_id)
            .collect()
    }

    #[test]
    fn a_work_chat_hides_what_lies_behind_its_gap() {
        let store = work_chat(
            (1..=30).chain(101..=150),
            SyncState {
                oldest_loaded: Some(at(101)),
                has_more: true,
                ..SyncState::default()
            },
        );
        let newest: Vec<String> = (101..=150).map(|minute| minute.to_string()).collect();
        assert_eq!(shown(&store), newest);
        assert!(hides(&store, CHAT, "30"));
        assert!(!hides(&store, CHAT, "101"));
        assert!(!hides(&store, CHAT, "60"), "not in the cache at all");
    }

    #[test]
    fn a_history_read_to_its_start_shows_everything() {
        let state = SyncState {
            oldest_loaded: Some(at(3)),
            has_more: false,
            ..SyncState::default()
        };
        // Teams lists a chat by last change: the first message got a reaction later.
        let store = work_chat(1..=5, state);
        assert_eq!(shown(&store).len(), 5);
        assert!(!hides(&store, CHAT, "1"));
        let never_paged = work_chat(1..=5, SyncState::default());
        assert_eq!(shown(&never_paged).len(), 5);
    }
}
