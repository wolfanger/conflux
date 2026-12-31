//! Changing a chat you have: who is in it, its name and its picture, asked of Teams or, in the
//! demo, done to the made-up chats.

use chatsvc::HistoryShare;
use chrono::Utc;
use store::{AvatarRecord, ChatRecord, MemberRecord, MessageRecord, Store};
use teams_core::roster_event::{RosterChange, RosterEvent, SharedHistory, merge_members};
use teams_core::{GroupPicture, SyncEngine as Engine};

#[derive(Debug, Clone)]
pub enum ChatChange {
    Add {
        people: Vec<MemberRecord>,
        share: HistoryShare,
    },
    Remove {
        user_id: String,
    },
    /// Empty: the chat goes by its people again.
    Rename(String),
    Picture(GroupPicture),
    Leave,
}

/// Whether the engine took it, and the chat list has to be drawn again.
pub async fn change(
    engine: &Engine,
    store: &Store,
    me: Option<&str>,
    chat_id: &str,
    change: ChatChange,
) -> Result<(), teams_core::Error> {
    match change {
        ChatChange::Add { people, share } => {
            engine.add_chat_members(chat_id, &people, share).await?;
        }
        ChatChange::Remove { user_id } if store::is_bot_id(&user_id) => {
            engine.remove_chat_agent(chat_id, &user_id).await?;
        }
        ChatChange::Remove { user_id } => engine.remove_chat_member(chat_id, &user_id).await?,
        ChatChange::Rename(topic) => return engine.rename_chat(chat_id, &topic).await,
        ChatChange::Picture(picture) => return engine.set_chat_picture(chat_id, picture).await,
        ChatChange::Leave => return engine.leave_chat(chat_id).await,
    }
    // The people changed at Teams: that the list names them only later is no failure.
    if let Err(error) = name_people(store, me, chat_id) {
        log::warn!("chat not summed up again: {error}");
    }
    Ok(())
}

/// The names under and instead of the title, which teams-core renews with the next sync only.
fn name_people(store: &Store, me: Option<&str>, chat_id: &str) -> Result<(), store::Error> {
    let Some(mut chat) = store.chat(chat_id)? else {
        return Ok(());
    };
    chat.member_summary = others(&chat, me);
    store.upsert_chats(std::slice::from_ref(&chat))
}

fn others(chat: &ChatRecord, me: Option<&str>) -> String {
    let names: Vec<&str> = chat
        .members
        .iter()
        .filter(|member| member.user_id.as_deref() != me)
        .map(|member| member.display_name.as_str())
        .collect();
    names.join(", ")
}

/// The demo's chat changes, with the line Teams writes about it into the chat.
pub fn demo(
    store: &Store,
    (me, my_name): (&str, &str),
    chat_id: &str,
    change: ChatChange,
) -> Result<(), store::Error> {
    let Some(mut chat) = store.chat(chat_id)? else {
        return Ok(());
    };
    let mut event = RosterEvent {
        change: RosterChange::Renamed,
        initiator_id: Some(me.to_owned()),
        initiator_name: Some(my_name.to_owned()),
        member_ids: Vec::new(),
        member_names: Vec::new(),
        unknown_members: 0,
        history: SharedHistory::None,
        topic: None,
        app_name: None,
    };
    let name = |event: &mut RosterEvent, people: &[MemberRecord]| {
        event.member_ids = people
            .iter()
            .filter_map(|one| one.user_id.clone())
            .collect();
        event.member_names = people
            .iter()
            .map(|one| Some(one.display_name.clone()))
            .collect();
    };
    match change {
        ChatChange::Add { people, share } => {
            merge_members(&mut chat.members, &people);
            name(&mut event, &people);
            event.change = RosterChange::Added;
            event.history = match share {
                HistoryShare::None => SharedHistory::None,
                HistoryShare::Days(days) => SharedHistory::Days(days),
                HistoryShare::All => SharedHistory::All,
            };
        }
        ChatChange::Remove { user_id } => {
            let (gone, stay): (Vec<MemberRecord>, Vec<MemberRecord>) = chat
                .members
                .drain(..)
                .partition(|member| member.user_id.as_deref() == Some(user_id.as_str()));
            chat.members = stay;
            name(&mut event, &gone);
            event.change = RosterChange::Removed;
        }
        ChatChange::Rename(topic) => {
            event.topic = (!topic.is_empty()).then(|| topic.clone());
            chat.title = topic;
        }
        ChatChange::Picture(picture) => {
            let url = format!(
                "https://demo.example/picture-{}",
                Utc::now().timestamp_millis()
            );
            store.upsert_avatar(&AvatarRecord {
                user_id: teams_core::chat_picture_key(&url),
                bytes: Some(picture.jpeg),
                content_type: "image/jpeg".to_owned(),
                fetched_at: Utc::now(),
            })?;
            chat.picture_url = Some(url);
            chat.picture_known = true;
            event.change = RosterChange::PictureChanged;
        }
        ChatChange::Leave => {
            store.remove_chats(&[chat_id.to_owned()])?;
            return Ok(());
        }
    }
    chat.member_summary = others(&chat, Some(me));
    store.upsert_chats(std::slice::from_ref(&chat))?;
    let now = Utc::now();
    store.upsert_messages(&[MessageRecord {
        conversation_id: chat_id.to_owned(),
        message_id: format!("demo-line-{}", now.timestamp_micros()),
        created_at: now,
        links_json: "[]".to_owned(),
        attachments_json: "[]".to_owned(),
        reactions_json: "[]".to_owned(),
        mentions_json: "[]".to_owned(),
        call_event_json: Some(event.to_json()),
        ..MessageRecord::default()
    }])
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: (&str, &str) = ("me", "Me");

    fn person(id: &str, name: &str) -> MemberRecord {
        MemberRecord {
            user_id: Some(id.to_owned()),
            display_name: name.to_owned(),
        }
    }

    fn group() -> Store {
        let store = Store::open_in_memory().unwrap();
        store
            .upsert_chats(&[ChatRecord {
                id: "group".to_owned(),
                kind: "group".to_owned(),
                title: "Plans".to_owned(),
                members: vec![person("me", "Me"), person("ann", "Ann")],
                ..ChatRecord::default()
            }])
            .unwrap();
        store
    }

    fn lines(store: &Store) -> Vec<String> {
        let messages = store.messages("group", None, 50).unwrap();
        messages
            .iter()
            .filter_map(crate::system_lines::line)
            .collect()
    }

    #[test]
    fn people_come_and_go_and_the_chat_says_so() {
        let store = group();
        let change = ChatChange::Add {
            people: vec![person("bo", "Bo"), person("ann", "Ann")],
            share: HistoryShare::All,
        };
        demo(&store, ME, "group", change).unwrap();
        let chat = store.chat("group").unwrap().unwrap();
        assert_eq!(chat.members.len(), 3);
        assert_eq!(chat.member_summary, "Ann, Bo");
        let change = ChatChange::Remove {
            user_id: "ann".to_owned(),
        };
        demo(&store, ME, "group", change).unwrap();
        let chat = store.chat("group").unwrap().unwrap();
        assert_eq!(chat.member_summary, "Bo");
        assert_eq!(lines(&store).len(), 2);
    }

    #[test]
    fn without_a_name_the_chat_goes_by_its_people() {
        let store = group();
        demo(&store, ME, "group", ChatChange::Rename(String::new())).unwrap();
        let chat = store.chat("group").unwrap().unwrap();
        assert_eq!(chat.display_title(), "Ann");
    }

    #[test]
    fn a_left_chat_is_gone() {
        let store = group();
        demo(&store, ME, "group", ChatChange::Leave).unwrap();
        assert!(store.chat("group").unwrap().is_none());
    }
}
