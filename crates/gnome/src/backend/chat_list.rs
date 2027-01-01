//! A chat's place in your list: read or unread, muted, hidden; and what a channel tells you about.
//! Only you see these changes.

use chrono::{Duration, Utc};
use store::{ChannelNotifications, ChatRecord, Store};
use teams_core::SyncEngine as Engine;

use crate::i18n::gettext;

#[derive(Debug, Clone)]
pub enum ListChange {
    Read,
    /// From its last message on.
    Unread,
    Muted(bool),
    /// Off the list until somebody writes there again.
    Hidden,
    /// Back in the list (Undo), as it was before.
    Shown(Box<ChatRecord>),
}

impl ListChange {
    /// The notice when Teams did not take it.
    pub fn failed(&self) -> String {
        match self {
            ListChange::Read => gettext("Could not mark the chat as read"),
            ListChange::Unread => gettext("Could not mark the chat as unread"),
            ListChange::Muted(true) => gettext("Could not mute the chat"),
            ListChange::Muted(false) => gettext("Could not unmute the chat"),
            ListChange::Hidden => gettext("Could not hide the chat"),
            ListChange::Shown(_) => gettext("Could not show the chat again"),
        }
    }
}

impl super::Backend {
    /// What Teams, and with it this app, tells you about a channel's posts.
    pub async fn set_channel_notifications(
        &self,
        channel_id: &str,
        notifications: ChannelNotifications,
    ) -> Result<(), String> {
        if self.demo {
            return self
                .store
                .set_channel_notifications(channel_id, notifications)
                .map_err(|error| error.to_string());
        }
        let engine = self.live_engine()?;
        let id = channel_id.to_owned();
        crate::runtime::run(async move {
            engine
                .set_channel_notifications(&id, notifications)
                .await
                .map_err(|error| {
                    let reason = super::live::logged_reason(&error);
                    log::warn!("channel notifications not saved: {reason}");
                    error.to_string()
                })
        })
        .await
        .unwrap_or_else(|| Err(gettext("Could not change the notifications")))
    }
}

/// The engine changes the cache when Teams has it, and says that the list changed.
pub async fn change(
    engine: &Engine,
    chat_id: &str,
    change: &ListChange,
) -> Result<(), teams_core::Error> {
    match change {
        ListChange::Read => engine.mark_read(chat_id).await,
        ListChange::Unread => engine.mark_unread(chat_id).await,
        ListChange::Muted(muted) => engine.set_chat_muted(chat_id, *muted).await,
        ListChange::Hidden => engine.hide_chat(chat_id).await,
        ListChange::Shown(chat) => match engine.unhide_chat(chat_id).await {
            // Nobody wrote in it yet, so Teams does not know it: only the cache had it.
            Err(error) if engine.is_missing_unconfirmed_one_on_one(chat, &error)? => {
                // Unless the other person began it meanwhile.
                if !listed(engine.store(), chat_id)? {
                    restore(engine.store(), chat)?;
                }
                Ok(())
            }
            answer => answer,
        },
    }
}

/// The same in the demo's store.
pub fn demo(store: &Store, chat_id: &str, change: &ListChange) -> Result<(), store::Error> {
    match change {
        ListChange::Read => store.mark_chat_read(chat_id, Utc::now()),
        ListChange::Unread => {
            let last = store.chat(chat_id)?.and_then(|chat| chat.last_message_at);
            match last {
                Some(last) => store.mark_chat_unread(chat_id, last - Duration::milliseconds(1)),
                None => Ok(()),
            }
        }
        ListChange::Muted(muted) => store.set_chat_muted(chat_id, *muted),
        ListChange::Hidden => store.remove_chats(&[chat_id.to_owned()]).map(|_| ()),
        ListChange::Shown(chat) => restore(store, chat),
    }
}

/// Whether the cache has the chat, for a 1:1 chat also with its two people the other way round.
fn listed(store: &Store, chat_id: &str) -> Result<bool, store::Error> {
    if store.chat(chat_id)?.is_some() {
        return Ok(true);
    }
    let Some([first, second]) = teams_core::native::one_on_one_ids(chat_id) else {
        return Ok(false);
    };
    let reversed = format!("19:{second}_{first}@unq.gbl.spaces");
    Ok(store.chat(&reversed)?.is_some())
}

fn restore(store: &Store, chat: &ChatRecord) -> Result<(), store::Error> {
    store.upsert_chats(std::slice::from_ref(chat))?;
    // An update of a chat leaves this alone.
    store.set_chat_muted(&chat.id, chat.muted)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_one_on_one_chat_is_found_with_its_people_either_way_round() {
        let store = Store::open_in_memory().unwrap();
        let (a, b) = (
            "11111111-1111-1111-1111-111111111111",
            "22222222-2222-2222-2222-222222222222",
        );
        let id = |first, second| format!("19:{first}_{second}@unq.gbl.spaces");
        assert!(!listed(&store, &id(a, b)).unwrap());
        store
            .upsert_chats(&[ChatRecord {
                id: id(b, a),
                kind: "oneOnOne".to_owned(),
                ..ChatRecord::default()
            }])
            .unwrap();
        assert!(listed(&store, &id(a, b)).unwrap() && listed(&store, &id(b, a)).unwrap());
    }

    #[test]
    fn a_chat_is_marked_muted_hidden_and_shown_again_as_it_was() {
        let store = Store::open_in_memory().unwrap();
        super::super::demo::seed(&store);
        let id = store
            .sidebar()
            .unwrap()
            .chats
            .into_iter()
            .find(|chat| !chat.unread && !chat.muted && chat.last_message_at.is_some())
            .unwrap()
            .id;
        let now = || store.chat(&id).unwrap();
        demo(&store, &id, &ListChange::Unread).unwrap();
        assert!(now().unwrap().unread);
        demo(&store, &id, &ListChange::Muted(true)).unwrap();
        let before = now().unwrap();
        assert!(before.muted && before.unread);
        demo(&store, &id, &ListChange::Hidden).unwrap();
        assert!(now().is_none());
        demo(&store, &id, &ListChange::Shown(Box::new(before.clone()))).unwrap();
        let again = now().unwrap();
        assert!(again.muted && again.unread);
        assert_eq!(again.last_message_at, before.last_message_at);
        demo(&store, &id, &ListChange::Read).unwrap();
        demo(&store, &id, &ListChange::Muted(false)).unwrap();
        let last = now().unwrap();
        assert!(!last.unread && !last.muted);
    }
}
