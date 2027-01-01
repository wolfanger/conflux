//! Pinned chats. Teams keeps them in the chat list's Favorites folder, in the order you gave them
//! there, and a chat is in one folder at a time: pinning one takes it out of its own section.

use std::time::Duration;

use store::{FolderRecord, Store};
use teams_core::SyncEngine as Engine;
use tokio::sync::Mutex;

/// How teams-core stores the kind of the folder with the pinned chats.
const FAVORITES: &str = "Favorites";

/// How long a failed change waits for the folders as Teams has them now.
const RECHECK: Duration = Duration::from_secs(10);

/// One change at a time: each answer is the whole folder list, and an older one that came last
/// would take a chat pinned meanwhile out of the list again.
static CHANGING: Mutex<()> = Mutex::const_new(());

/// The folder with the pinned chats; `None` until Teams' folders were read once.
pub fn favorites(store: &Store) -> Result<Option<FolderRecord>, store::Error> {
    let folders = store.folders()?;
    Ok(folders.into_iter().find(|folder| folder.kind == FAVORITES))
}

fn holds(folder: &FolderRecord, chat_id: &str) -> bool {
    folder.conversation_ids.iter().any(|id| id == chat_id)
}

/// Pins a chat below the ones already pinned, or unpins it, as Rusty Teams' `ListChange::Pinned`.
/// The engine stores Teams' answer and says that the folders changed.
pub async fn change(engine: &Engine, chat_id: &str, pinned: bool) -> Result<(), teams_core::Error> {
    let _changing = CHANGING.lock().await;
    let Err(error) = write(engine, chat_id, pinned).await else {
        return Ok(());
    };
    // Teams may have made the change although its answer got lost, or the cached folder is gone.
    let read = tokio::time::timeout(RECHECK, engine.refresh_folder_list()).await;
    let made = matches!(read, Ok(Ok(())))
        && favorites(engine.store())?.is_some_and(|folder| holds(&folder, chat_id) == pinned);
    if made { Ok(()) } else { Err(error) }
}

async fn write(engine: &Engine, chat_id: &str, pinned: bool) -> Result<(), teams_core::Error> {
    let folder = match favorites(engine.store())? {
        Some(folder) => folder,
        None => {
            engine.refresh_folder_list().await?;
            favorites(engine.store())?.ok_or_else(|| {
                teams_core::Error::Folders("Teams lists no Favorites folder".to_owned())
            })?
        }
    };
    // Pinning a pinned chat again would move it to the end.
    if holds(&folder, chat_id) == pinned {
        return Ok(());
    }
    if pinned {
        engine.move_to_folder(chat_id, &folder.id, None).await
    } else {
        engine.remove_from_folder(chat_id, &folder.id).await
    }
}

/// The same in the demo's store.
pub fn demo(store: &Store, chat_id: &str, pinned: bool) -> Result<(), store::Error> {
    let mut folders = store.folders()?;
    if !folders.iter().any(|folder| folder.kind == FAVORITES) {
        folders.insert(
            0,
            FolderRecord {
                id: "demo-favorites".to_owned(),
                name: FAVORITES.to_owned(),
                kind: FAVORITES.to_owned(),
                expanded: true,
                sort_type: None,
                unread_only: false,
                conversation_ids: Vec::new(),
                emoji: None,
            },
        );
    }
    for folder in &mut folders {
        let favorites = folder.kind == FAVORITES;
        if favorites && holds(folder, chat_id) == pinned {
            return Ok(());
        }
        if pinned || favorites {
            folder.conversation_ids.retain(|id| id != chat_id);
        }
        if pinned && favorites {
            folder.conversation_ids.push(chat_id.to_owned());
        }
    }
    store.replace_folders(&folders, &store.pinned_channel_ids()?)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex as StdMutex, PoisonError};

    use graph::Graph;
    use teams_core::{
        BoxFuture, ChatFolder, Error, FolderChange, FolderKind, FolderSource, TeamLayoutAnswer,
    };

    use super::*;

    type Answer<'a, T> = BoxFuture<'a, Result<T, Error>>;

    /// Teams with one Favorites folder. Each change is made at once and answered after the next of
    /// `delays`, in seconds; `lost`: the answer is an error.
    struct Teams {
        pinned: StdMutex<Vec<String>>,
        delays: StdMutex<Vec<u64>>,
        lost: bool,
    }

    impl Teams {
        fn list(&self) -> Vec<ChatFolder> {
            vec![ChatFolder {
                id: "favorites".to_owned(),
                name: FAVORITES.to_owned(),
                kind: FolderKind::Favorites,
                expanded: true,
                sort_type: None,
                unread_only: false,
                conversation_ids: self.pinned().clone(),
                emoji: None,
            }]
        }

        fn pinned(&self) -> std::sync::MutexGuard<'_, Vec<String>> {
            self.pinned.lock().unwrap_or_else(PoisonError::into_inner)
        }

        fn answer(&self) -> Answer<'_, Vec<ChatFolder>> {
            let list = self.list();
            let delay = self.delays.lock().unwrap().pop().unwrap_or_default();
            Box::pin(async move {
                tokio::time::sleep(Duration::from_secs(delay)).await;
                if self.lost {
                    return Err(Error::Unsupported("an answer"));
                }
                Ok(list)
            })
        }
    }

    impl FolderSource for Teams {
        fn folders(&self) -> Answer<'_, Vec<ChatFolder>> {
            Box::pin(async { Ok(self.list()) })
        }
        fn pinned_channels(&self) -> Answer<'_, Vec<String>> {
            Box::pin(async { Ok(Vec::new()) })
        }
        fn team_layout(&self) -> Answer<'_, TeamLayoutAnswer> {
            Box::pin(async { Err(Error::Unsupported("team layout")) })
        }
        fn section_settings(&self) -> Answer<'_, teams_core::ChatSectionSettings> {
            Box::pin(async { Err(Error::Unsupported("section settings")) })
        }
        fn set_section_enabled(&self, _: teams_core::ChatSection, _: bool) -> Answer<'_, ()> {
            Box::pin(async { Err(Error::Unsupported("section settings")) })
        }
        fn set_folder_expanded<'a>(&'a self, _: &'a str, _: bool) -> Answer<'a, ()> {
            Box::pin(async { Err(Error::Unsupported("expanding")) })
        }
        fn move_to_folder<'a>(
            &'a self,
            chat_id: &'a str,
            _: &'a str,
            _: Option<usize>,
        ) -> Answer<'a, Vec<ChatFolder>> {
            self.pinned().push(chat_id.to_owned());
            self.answer()
        }
        fn remove_from_folder<'a>(
            &'a self,
            chat_id: &'a str,
            _: &'a str,
        ) -> Answer<'a, Vec<ChatFolder>> {
            self.pinned().retain(|id| id != chat_id);
            self.answer()
        }
        fn change_folders(&self, _: FolderChange) -> Answer<'_, Vec<ChatFolder>> {
            Box::pin(async { Err(Error::Unsupported("sections")) })
        }
    }

    async fn engine(delays: Vec<u64>, lost: bool) -> Engine {
        let session = super::super::live::tests::session_without_a_tab().await;
        let store = Arc::new(Store::open_in_memory().unwrap());
        Engine::new(Graph::new(session), store).with_folder_source(Arc::new(Teams {
            pinned: StdMutex::default(),
            delays: StdMutex::new(delays),
            lost,
        }))
    }

    #[tokio::test(start_paused = true)]
    async fn two_quick_pins_are_both_kept() {
        // The first change is answered last.
        let engine = engine(vec![1, 5], false).await;
        engine.refresh_folder_list().await.unwrap();
        let (a, b) = tokio::join!(change(&engine, "a", true), change(&engine, "b", true));
        a.and(b).unwrap();
        assert_eq!(pinned(engine.store()), ["a", "b"]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_pin_whose_answer_got_lost_is_read_again() {
        let engine = engine(Vec::new(), true).await;
        change(&engine, "a", true).await.unwrap();
        assert_eq!(pinned(engine.store()), ["a"]);
        change(&engine, "a", false).await.unwrap();
        assert!(pinned(engine.store()).is_empty());
    }

    fn pinned(store: &Store) -> Vec<String> {
        favorites(store)
            .unwrap()
            .map(|folder| folder.conversation_ids)
            .unwrap_or_default()
    }

    #[test]
    fn a_pinned_chat_goes_below_the_others_and_leaves_its_section() {
        let folder = tempfile::tempdir().unwrap();
        let store = Store::open(&folder.path().join("pins.db")).unwrap();
        assert!(favorites(&store).unwrap().is_none());
        let section = FolderRecord {
            id: "own".to_owned(),
            name: "Project".to_owned(),
            kind: "UserCreated".to_owned(),
            expanded: true,
            sort_type: None,
            unread_only: false,
            conversation_ids: vec!["b".to_owned(), "c".to_owned()],
            emoji: None,
        };
        store
            .replace_folders(&[section], &["channel".to_owned()])
            .unwrap();

        demo(&store, "a", true).unwrap();
        demo(&store, "b", true).unwrap();
        // Again changes nothing, the order least of all.
        demo(&store, "a", true).unwrap();
        assert_eq!(pinned(&store), ["a", "b"]);
        let own = store.folders().unwrap().pop().unwrap();
        assert_eq!(own.conversation_ids, ["c"]);

        demo(&store, "a", false).unwrap();
        // Not pinned: its section keeps it.
        demo(&store, "c", false).unwrap();
        assert_eq!(pinned(&store), ["b"]);
        let own = store.folders().unwrap().pop().unwrap();
        assert_eq!(own.conversation_ids, ["c"]);
        assert_eq!(store.pinned_channel_ids().unwrap(), ["channel"]);
    }
}
