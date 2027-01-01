//! What the UI talks to. Both backends share one shape: the UI reads the local cache (`Store`)
//! directly, because those reads are fast SQLite queries, and sends everything that touches the
//! network as a [`Command`]. Changes come back as [`Event`]s on the GLib main loop.

mod browser_host;
mod calendar;
pub mod chat_list;
pub mod chats;
pub use calendar::{
    delete_failed, load_failed as calendar_load_failed, meet_now_failed, response_failed,
};
pub mod demo;
pub mod history;
mod library;
pub mod marks;
pub use library::UploadEvent;
pub mod live;
mod live_backoff;
mod org_watch;
mod out_of_office;
pub use out_of_office::{
    load_failed as automatic_replies_load_failed, save_failed as automatic_replies_save_failed,
};
mod personal;
mod personal_sync;
pub mod pins;
mod recap;
mod reminders;
mod scheduled;
pub mod teams;
pub use recap::RecapFile;
pub use scheduled::{Change, Scheduled};
mod renewal_wait;

use crate::attachment::Attachment;
use crate::i18n::{gettext, tr};
use std::collections::HashMap;
use std::sync::Arc;

use store::{MessageRecord, Store};
use tokio::sync::{mpsc, watch};

/// How a download goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadEvent {
    Progress(u8),
    Done(Result<std::path::PathBuf, String>),
}

const DEMO_DOWNLOAD_STEPS: u8 = 10;
const DEMO_DOWNLOAD_STEP: std::time::Duration = std::time::Duration::from_millis(150);
const IMAGE_RETRY: std::time::Duration = std::time::Duration::from_millis(500);
/// How long a picture another view is fetching is waited for: 20 × 500 ms.
const IMAGE_RETRIES: usize = 20;
/// How long Teams web gets to renew an expired session; the call engine waits as long.
pub(crate) const RENEWAL_WAIT: std::time::Duration = renewal_wait::WAIT;

/// The sync engine once signed in; the UI reads through it what is not in the cache.
pub(crate) type Engine = teams_core::SyncEngine<graph::Graph>;
pub(crate) type EngineWatch = watch::Receiver<Option<Arc<Engine>>>;

/// How long a picture opened in the image viewer is kept.
const PICTURE_KEEP: std::time::Duration = std::time::Duration::from_secs(7 * 24 * 3600);
pub const META_USER_ID: &str = "me_user_id";
pub const META_DISPLAY_NAME: &str = "me_display_name";

/// A message as the composer made it: Teams HTML with "@Name" where each mention goes, and the
/// people those name (teams-core turns them into Teams mentions on sending).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Body {
    pub html: String,
    pub mentions: Vec<teams_core::MentionInput>,
}

impl Body {
    /// Its text without formatting.
    pub fn plain_text(&self) -> String {
        if self.html.trim().is_empty() {
            return String::new();
        }
        teams_core::Draft::from_spans(&teams_core::html_to_spans(&self.html)).plain_text()
    }

    pub fn is_empty(&self) -> bool {
        self.plain_text().trim().is_empty()
    }

    /// The HTML with its mentions as Teams shows them, for messages the demo stores itself.
    pub fn shown_html(&self) -> String {
        teams_core::apply_mentions(&self.html, &self.mentions).0
    }
}

pub use demo::voice_file as demo_voice_file;

#[derive(Debug, Clone)]
pub enum Command {
    /// A conversation was opened: fetch what is newer than the cache.
    Open(String),
    /// One post of a channel was opened (a channel meeting's chat): that post and its replies,
    /// also when it is older than the channel's cached pages (Rusty Teams'
    /// `open_channel_thread`).
    OpenThread {
        channel_id: String,
        root_id: String,
    },
    /// The next older page of a conversation. `loaded`, when given, hears how many messages it
    /// brought once it is read (none when it brought nothing new); dropped when it failed or
    /// could not be asked.
    LoadOlder {
        conversation_id: String,
        loaded: Option<async_channel::Sender<usize>>,
    },
    /// The chat list was scrolled near its end: the next page of older chats Teams lists
    /// (Rusty Teams' `request_older_chats`). The list hears of it as `SidebarChanged`; `done`
    /// hears when the page is in, or dropped when none could be asked for.
    LoadOlderChats {
        done: async_channel::Sender<()>,
    },
    Send {
        conversation_id: String,
        body: Body,
        /// Channel reply: the post it answers.
        thread_root_id: Option<String>,
        /// The messages it quotes, in this order, as Teams' Reply does; in a channel those of the
        /// thread.
        quote_ids: Vec<String>,
        /// A reply in a chat's thread that shows in the chat as well.
        share_in_main: bool,
        /// Files to upload and attach (chat files go to your OneDrive, channel files to the
        /// channel's folder, as Teams does).
        files: Vec<Attachment>,
    },
    /// Something about a team or its channels. `reply` hears the answer, or why there is none.
    Team {
        request: teams::TeamRequest,
        reply: teams::Reply,
    },
    /// Follow or unfollow a channel's thread. `done` hears when Teams has it, or why not.
    FollowThread {
        channel_id: String,
        root_id: String,
        follow: bool,
        done: async_channel::Sender<Result<(), String>>,
    },
    /// A recorded voice message for a chat. `done` hears when Teams has it, or why not.
    SendVoice {
        conversation_id: String,
        clip: std::sync::Arc<calling::voice_recording::VoiceClip>,
        done: async_channel::Sender<Result<(), String>>,
    },
    /// Adds (`on`) or removes your reaction: a Teams reaction id such as `like`.
    React {
        conversation_id: String,
        message_id: String,
        reaction: String,
        on: bool,
    },
    Edit {
        conversation_id: String,
        message_id: String,
        body: Body,
    },
    /// Deletes your message; Teams keeps it restorable (`undo`).
    Delete {
        conversation_id: String,
        message_id: String,
        undo: bool,
    },
    /// Forwards 1 to 5 messages of a conversation, oldest first, to a chat or channel with an
    /// optional comment (Markdown), as Rusty Teams' Forward. `done` hears whether it went, or why
    /// not; the target's new message comes as `MessagesChanged`.
    Forward {
        source_conversation_id: String,
        target_conversation_id: String,
        message_ids: Vec<String>,
        comment: String,
        done: async_channel::Sender<Result<(), String>>,
    },
    /// You are typing (sent at most every 20 seconds, as Rusty Teams does).
    Typing {
        conversation_id: String,
        thread_root_id: Option<String>,
    },
    /// New chat: a 1:1 or a group chat with these people (user ids), created with its first
    /// message, as Teams creates it.
    NewChat {
        people: Vec<String>,
        topic: Option<String>,
        body: Body,
    },
    /// New channel post, with files for the channel's folder.
    Post {
        channel_id: String,
        body: Body,
        files: Vec<Attachment>,
    },
    MarkRead(String),
    /// The chat list's Mark All as Read, as Rusty Teams' `mark_list_read` (#1411): these chats,
    /// and every channel through Teams' own "mark all channels read" when `channels`. `done`
    /// hears when all went; failures are logged, a refused channel mark also shows.
    MarkAllRead {
        chat_ids: Vec<String>,
        channels: bool,
        done: async_channel::Sender<()>,
    },
    /// Teams' Read receipts setting (`readReceiptsEnabled`), saved to the Teams account as Rusty
    /// Teams' Settings › Chats › Read receipts. `saved` hears whether Teams took it; the cache
    /// changes only when it did.
    SetReadReceipts {
        on: bool,
        saved: async_channel::Sender<bool>,
    },
    /// An activity item was opened: by the id of its message in the feed.
    MarkActivityRead(String),
    MarkAllActivityRead,
    FetchAvatars(Vec<String>),
    /// Changes a chat: its people, name or picture, or leaves it. `reply` hears how it went.
    ChangeChat {
        chat_id: String,
        change: chats::ChatChange,
        reply: async_channel::Sender<Result<(), String>>,
    },
    /// Pins a chat on top of the chat list, or unpins it, as in Teams. The list hears of it as
    /// `SidebarChanged`; a refusal shows as `Failed`. `done` hears when Teams has it, or dropped
    /// when it does not.
    PinChat {
        chat_id: String,
        pinned: bool,
        done: async_channel::Sender<()>,
    },
    /// Marks a chat as read or unread, mutes or hides it. Answers as [`Command::PinChat`] does.
    ListChat {
        chat_id: String,
        change: chat_list::ListChange,
        done: async_channel::Sender<()>,
    },
    /// Whether your organization lets you change your picture.
    MayChangePicture(async_channel::Sender<Result<bool, String>>),
    /// Your own picture, or none for your initials. `reply` hears how it went.
    ChangeOwnPicture {
        picture: Option<teams_core::GroupPicture>,
        reply: async_channel::Sender<Result<(), String>>,
    },
    ShowSignIn,
    /// The offline banner's Try Again: connect now instead of at the end of the wait.
    TryAgain,
    /// Sets your Teams status, or resets it with `None`.
    SetAvailability(Option<chatsvc::ForcedAvailability>),
    /// Sets your status message, or clears it with `None`.
    SetStatusNote(Option<chatsvc::StatusNote>),
    /// Follow these people's presence (user ids): read it now and keep it updated.
    WatchPresence(Vec<String>),
    /// Reads your automatic replies, Outlook's setting that Teams' "Schedule out of office"
    /// shows (`/me/mailboxSettings`). `done` hears them, or why not.
    LoadAutomaticReplies {
        done: async_channel::Sender<Result<crate::out_of_office::AutomaticReplies, String>>,
    },
    /// Saves your automatic replies; `done` hears whether Outlook took them. Teams shows you
    /// Out of office by itself while they are in effect, so your status is read again after.
    SetAutomaticReplies {
        replies: crate::out_of_office::AutomaticReplies,
        done: async_channel::Sender<Result<(), String>>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Connection {
    Connecting,
    /// The sign-in browser window is opening or waits for the user.
    SignIn,
    Online,
    Offline(String),
    NoBrowser(String),
    /// The sign-in window did not open, even after the browser was started again: the banner's
    /// Sign In tries again.
    SignInFailed(String),
    /// Work Teams refused a personal Microsoft account.
    UnsupportedAccount,
}

#[derive(Debug, Clone)]
pub enum Event {
    Connection(Connection),
    SidebarChanged,
    /// Messages were saved, unsaved, pinned or unpinned, or Teams' lists of them were read.
    MarksChanged,
    /// Something was pinned in this conversation, or no longer is.
    PinsChanged(String),
    /// A chat marked as unread was read on another device.
    UnreadMarkGone(String),
    /// The stored activity feed changed.
    ActivityChanged,
    /// A file of a message being sent is uploading: the file's name and how far, in percent.
    /// The message is sent (or fails) after the last file's 100.
    UploadProgress {
        conversation_id: String,
        file: String,
        percent: u8,
    },
    MessagesChanged(String),
    /// Who has seen your messages in this chat changed; `None`: the Read receipts setting did.
    ReceiptsChanged(Option<String>),
    AvatarsChanged,
    /// A new message from someone else, for a desktop notification.
    Incoming(Incoming),
    /// Sending failed: the text goes back into the composer if it is still empty.
    SendFailed {
        conversation_id: String,
        reply: ReplyTo,
        body: Body,
        /// The files it carried, to attach again.
        files: Vec<Attachment>,
        error: String,
    },
    /// Your Teams status, as Teams reports it.
    OwnStatus(chatsvc::PresenceStatus),
    /// A status change did not go through; the text says which ("Status failed", "Status message
    /// failed"), in English (`gettext_noop`): the status menu translates it.
    StatusFailed(&'static str),
    /// Someone's presence changed.
    PresenceChanged,
    /// Someone types in a conversation (`active`), or stopped.
    Typing {
        conversation_id: String,
        user_id: String,
        name: String,
        active: bool,
    },
    /// A request failed; the text says what, for a toast.
    Failed(String),
    /// A new chat exists: open it.
    ChatCreated(String),
    /// A new chat could not be made: its first message goes back.
    NewChatFailed {
        body: Body,
        error: String,
    },
    /// The account's organizations, read once per start of a session.
    Orgs(Vec<crate::orgs::Org>),
    /// A new chat message from someone else in an org that is not open.
    OrgMessage {
        org_id: String,
        conversation_id: String,
    },
    /// An org that is not open refuses to renew its session (`needed`), or works again.
    OrgSignIn {
        org_id: String,
        needed: bool,
    },
    /// The proxy in front of the browser blocks the live updates of an org that is not open
    /// (`blocked`), or they work again.
    OrgLiveBlocked {
        org_id: String,
        blocked: bool,
    },
    /// Someone calls.
    Ring(calling::IncomingRing),
    /// A ring stopped: answered here or elsewhere, declined, or the caller gave up.
    RingEnded {
        ring_id: u64,
        kind: calling::EndKind,
    },
    /// The work path was refused a personal Microsoft account (`AADSTS9002332`): the account
    /// folder goes over to the personal path, as Rusty Teams' `SwitchToPersonal` relaunch.
    SwitchToPersonal,
}

/// What a message answers: its thread, the messages it quotes, and whether a reply in a chat's
/// thread goes to the chat too.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReplyTo {
    pub thread_root_id: Option<String>,
    pub quote_ids: Vec<String>,
    pub share_in_main: bool,
}

/// Unsent texts by conversation or thread, and what each answers.
pub type Drafts = std::collections::HashMap<String, (Body, ReplyTo, Vec<Attachment>)>;

/// A person found for New chat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub user_id: String,
    pub name: String,
    pub mail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Incoming {
    pub conversation_id: String,
    pub message_id: String,
    pub title: String,
    pub body: String,
    /// Names you in a channel: a later post there does not take its place.
    pub channel_mention: bool,
}

#[derive(Clone)]
pub struct Backend {
    pub store: Arc<Store>,
    commands: mpsc::UnboundedSender<Command>,
    pub demo: bool,
    /// Work or school Teams, or a personal account's Teams Free.
    pub context: crate::account::TeamsContext,
    pub calls: crate::calls::Calls,
    /// What outlives a switch of organization in the live backend.
    live: Option<live::Shared>,
    engine: Option<EngineWatch>,
    /// The personal path's session and picture folder.
    personal: Option<personal::Personal>,
    /// Saved and pinned messages.
    marks: marks::SharedMarks,
    /// The event channel, kept across switches of organization.
    events: EventSender,
    /// This organization's loops, stopped when the window switches to another.
    tasks: Tasks,
    /// Keeps the demo database folder alive for the process lifetime.
    /// The demo's cache, removed at shutdown: the backend lives until the process ends, so its
    /// drop would not run.
    demo_folder: Option<Arc<tempfile::TempDir>>,
}

pub type Events = async_channel::Receiver<Event>;

/// The most an "@" lists.
const MENTION_CANDIDATES: usize = 8;
/// Chats Mark All as Read marks at the same time.
const MARK_ALL_LANES: usize = 4;
/// What a refused Mark All as Read says, with Teams' reason (Rusty Teams' `action_failed`).
fn mark_all_failed() -> String {
    gettext("Mark all as read failed")
}
pub(crate) type EventSender = async_channel::Sender<Event>;

impl Backend {
    pub fn send(&self, command: Command) {
        let _ = self.commands.send(command);
    }

    /// What the window offers for this account (Rusty Teams' `mode.capabilities()`).
    pub fn capabilities(&self) -> crate::account::Capabilities {
        self.context.capabilities()
    }

    /// The demo's folder for this process, removed at shutdown; none in a live backend.
    pub fn demo_folder(&self) -> Option<&std::path::Path> {
        self.demo_folder.as_deref().map(tempfile::TempDir::path)
    }

    /// Stops ringing on this device and the sign-in browser, so its profile is free for the next
    /// start. Blocks briefly.
    pub fn shutdown(&self) {
        if let Some(folder) = &self.demo_folder
            && let Err(error) = std::fs::remove_dir_all(folder.path())
        {
            log::debug!("demo folder not removed: {error}");
        }
        if let crate::calls::Calls::Live(launcher) = &self.calls {
            crate::runtime::runtime().block_on(launcher.stop());
        }
        if let Some(live) = &self.live {
            crate::runtime::runtime().block_on(live.stop());
        }
    }

    /// Stops this backend for good, also the sign-in browser and the call engine: another one,
    /// for the personal path, takes its place. Blocks until the browser is gone.
    pub fn retire(&self) {
        self.tasks.abort_all();
        self.events.close();
        self.shutdown();
    }

    /// Opens `orgs`' active organization in place of this one: its own cache, and a new session
    /// and sync for its tenant (Rusty Teams restarts the app for this). This backend's loops stop;
    /// the sign-in browser, the call engine and the event channel stay. Nothing stops when the
    /// new cache cannot be opened.
    /// The new backend's events come on their own channel; this one's closes, so nothing it
    /// still sends reaches the new window.
    pub fn switch(&self, orgs: &crate::orgs::Orgs) -> std::io::Result<(Backend, Events)> {
        match &self.live {
            Some(live) => live::switch(self, live, orgs),
            None => demo::switch(self, orgs),
        }
    }

    /// What the chat list and header show for these people (user ids): Teams' live presence,
    /// else the last one cached. For a personal account, Offline without a device Teams names
    /// shows no dot, as in Rusty Teams.
    pub fn presences(&self, user_ids: &[String]) -> HashMap<String, crate::status::Seen> {
        if self.demo {
            return user_ids
                .iter()
                .filter_map(|id| Some((id.clone(), demo::presence(id)?)))
                .collect();
        }
        let engine = self
            .engine
            .as_ref()
            .and_then(|engine| engine.borrow().clone());
        let mut cached: Option<HashMap<String, String>> = None;
        let mut found = HashMap::new();
        for user_id in user_ids {
            let live = engine
                .as_ref()
                .and_then(|engine| engine.presence(user_id))
                .map(|presence| crate::status::seen_live(&presence));
            let seen = live.or_else(|| {
                let cached = cached.get_or_insert_with(|| {
                    self.store
                        .presences()
                        .unwrap_or_default()
                        .into_iter()
                        .collect()
                });
                cached
                    .get(user_id)
                    .map(|code| crate::status::seen_cached(code))
            });
            let seen = match &self.personal {
                Some(personal) if personal.without_device(user_id) => {
                    seen.map(crate::status::Seen::without_device)
                }
                _ => seen,
            };
            if let Some(seen) = seen.filter(|seen| seen.shown != crate::status::Shown::Unknown) {
                found.insert(user_id.clone(), seen);
            }
        }
        found
    }

    /// Who has seen your message in a chat, as Rusty Teams' `raw_receipts` and `shown_receipt`:
    /// Teams' read horizons of the chat, nothing while your Read receipts setting is off, for a
    /// personal account, in channels and before Teams told who read the chat.
    pub fn receipt(&self, record: &MessageRecord) -> teams_core::ReceiptState {
        if self.context == crate::account::TeamsContext::Personal
            || !teams_core::stored_chat_settings(&self.store)
                .settings()
                .read_receipts
        {
            return teams_core::ReceiptState::Unknown;
        }
        if self.demo {
            return demo::receipt(&self.store, record);
        }
        self.engine
            .as_ref()
            .and_then(|engine| engine.borrow().clone())
            .map_or(teams_core::ReceiptState::Unknown, |engine| {
                engine.receipt_state_for(record)
            })
    }

    /// Whether Teams lists older chats than the cache has, and whether they load right now
    /// (Rusty Teams' `older_chats`). Neither in the demo nor for a personal account.
    pub fn older_chats(&self) -> (bool, bool) {
        self.engine
            .as_ref()
            .and_then(|engine| engine.borrow().clone())
            .map_or((false, false), |engine| {
                (engine.has_older_chats(), engine.is_loading_older_chats())
            })
    }

    /// The group chat of a merged call, with you and `members` (user ids). The demo needs none.
    pub async fn call_group(&self, members: &[String]) -> Result<Option<String>, String> {
        if self.demo {
            return Ok(None);
        }
        let engine = self.live_engine()?;
        let members = members.to_vec();
        crate::runtime::run(async move {
            engine
                .create_group(&members, None)
                .await
                .map(Some)
                .map_err(|error| live::shorten(&error.to_string()))
        })
        .await
        .unwrap_or_else(|| Err("the app is closing".to_owned()))
    }

    /// The org's policy on recording and transcribing calls and meetings, as Rusty Teams reads it
    /// (`refresh_recording_policy`). `None` while unknown, and in the demo, where all is allowed.
    pub async fn recording_policy(&self) -> Option<teams_core::RecordingPolicy> {
        if self.demo {
            return None;
        }
        let engine = self.live_engine().ok()?;
        crate::runtime::run(async move {
            engine
                .recording_policy()
                .await
                .inspect_err(|error| log::debug!("recording policy not read: {error}"))
                .ok()
        })
        .await
        .flatten()
    }

    /// Where downloads go: the Downloads folder; the demo keeps its own in the temp folder.
    pub fn downloads_directory(&self) -> std::path::PathBuf {
        if self.demo {
            std::env::temp_dir().join(format!("{}-demo-downloads", crate::paths::scope()))
        } else {
            crate::files::downloads_directory()
        }
    }

    /// Where picture files go to be opened in the image viewer: the account's data folder,
    /// the demo's in the user's own cache folder, which other users cannot write to as they can
    /// to the temp folder. Those from a week ago and more are removed first: the viewer may
    /// still have a newer one open.
    pub fn picture_directory(&self) -> std::path::PathBuf {
        let directory = if self.demo {
            gtk::glib::user_cache_dir()
                .join(crate::paths::scope())
                .join("demo-pictures")
        } else {
            crate::paths::data_dir().join(crate::switch_account::OPENED_PICTURES)
        };
        crate::files::remove_older(&directory, PICTURE_KEEP, std::time::SystemTime::now());
        directory
    }

    /// Downloads a shared file into the downloads folder under a free name.
    pub fn download(&self, card: &teams_core::FileCard) -> async_channel::Receiver<DownloadEvent> {
        self.download_to(card, self.downloads_directory())
    }

    /// Downloads a shared file into `directory` under a free name.
    pub fn download_to(
        &self,
        card: &teams_core::FileCard,
        directory: std::path::PathBuf,
    ) -> async_channel::Receiver<DownloadEvent> {
        let (sender, receiver) = async_channel::unbounded();
        let (name, url, demo) = (card.name.clone(), card.open_url.clone(), self.demo);
        let engine = self
            .engine
            .as_ref()
            .and_then(|engine| engine.borrow().clone());
        crate::runtime::spawn(async move {
            let outcome = match (demo, engine) {
                (true, _) => demo_download(&directory, &name, &sender).await,
                (false, Some(engine)) => save_file(&engine, &url, &directory, &name, &sender).await,
                (false, None) => Err(gettext("Not connected to Teams yet")),
            };
            let _ = sender.send(DownloadEvent::Done(outcome)).await;
        });
        receiver
    }

    /// GIFs for the message box; an empty query finds what is popular now.
    pub async fn search_gifs(
        &self,
        query: &str,
    ) -> Result<Vec<teams_core::Gif>, crate::gifs::GifError> {
        use crate::gifs::GifError;
        if self.demo {
            return Ok(crate::gifs::demo(query));
        }
        let engine = self.live_engine().map_err(|_| GifError::Failed)?;
        let locale = gtk::glib::language_names().first().cloned();
        let language = crate::gifs::language(locale.as_deref().unwrap_or_default());
        let query = query.to_owned();
        let found = crate::runtime::run(async move {
            engine
                .search_gifs(&query, &language)
                .await
                .map_err(|error| match error {
                    teams_core::Error::GifsDisabled => GifError::Disabled,
                    error => {
                        log::warn!("GIFs not loaded: {}", live::logged_reason(&error));
                        GifError::Failed
                    }
                })
        });
        found.await.unwrap_or(Err(GifError::Failed))
    }

    /// The file of a picture in a message, downloaded once and then kept.
    pub async fn image_file(&self, image: &teams_core::ImageRef) -> Option<std::path::PathBuf> {
        if let Some(personal) = &self.personal {
            return personal.image_file(image).await;
        }
        let engine = self.engine.as_ref()?.borrow().clone()?;
        if let Some(path) = engine.image_path(image) {
            return Some(path);
        }
        let image = image.clone();
        crate::runtime::run(async move {
            match engine.fetch_image(&image).await {
                Ok(Some(path)) => Some(path),
                // Another view fetches it right now.
                Ok(None) => {
                    for _ in 0..IMAGE_RETRIES {
                        tokio::time::sleep(IMAGE_RETRY).await;
                        if let Some(path) = engine.image_path(&image) {
                            return Some(path);
                        }
                    }
                    None
                }
                Err(error) => {
                    log::debug!("picture not loaded: {error}");
                    None
                }
            }
        })
        .await
        .flatten()
    }

    /// The message box of a channel took the focus: reads who can be named there, so the first
    /// "@" does not wait for it. The engine keeps the answer for a while.
    pub fn prefetch_mentions(&self, channel_id: &str) {
        let engine = self.engine.as_ref();
        let Some(engine) = engine.and_then(|engine| engine.borrow().clone()) else {
            return;
        };
        let channel_id = channel_id.to_owned();
        crate::runtime::spawn(async move { engine.prefetch_channel_mentions(&channel_id).await });
    }

    /// Who and what an "@" may name, ranked by teams-core as in Rusty Teams' message box: the
    /// members (and Everyone in a group chat); in a channel also the channel, its team and the
    /// team's tags; then people from the directory.
    pub async fn mention_candidates(
        &self,
        conversation_id: &str,
        query: &str,
    ) -> Vec<teams_core::MentionCandidate> {
        // A personal account's messages carry no @mentions (`"mentions": "[]"`), as Rusty
        // Teams' personal send.
        if self.context == crate::account::TeamsContext::Personal {
            return Vec::new();
        }
        if self.demo {
            return demo::mention_candidates(&self.store, conversation_id, query);
        }
        let Some(engine) = self
            .engine
            .as_ref()
            .and_then(|engine| engine.borrow().clone())
        else {
            return Vec::new();
        };
        let (conversation_id, query) = (conversation_id.to_owned(), query.to_owned());
        crate::runtime::run(async move {
            engine
                .mention_candidates(&conversation_id, &query, MENTION_CANDIDATES)
                .await
        })
        .await
        .and_then(|found| {
            found
                .inspect_err(|error| log::warn!("mention lookup failed: {error}"))
                .ok()
        })
        .unwrap_or_default()
    }

    pub async fn search_people(&self, query: &str) -> Vec<Found> {
        self.find_people(query).await.unwrap_or_default()
    }

    /// The same, with none when the search did not work.
    pub async fn find_people(&self, query: &str) -> Option<Vec<Found>> {
        let query = query.trim().to_owned();
        if query.is_empty() {
            return Some(Vec::new());
        }
        if self.demo {
            let needle = query.to_lowercase();
            let found = demo::DIRECTORY
                .iter()
                .filter(|(_, name, mail)| {
                    name.to_lowercase().contains(&needle) || mail.contains(&needle)
                })
                .map(|(id, name, mail)| Found {
                    user_id: (*id).to_owned(),
                    name: (*name).to_owned(),
                    mail: Some((*mail).to_owned()),
                })
                .collect();
            return Some(found);
        }
        let engine = self
            .engine
            .as_ref()
            .and_then(|engine| engine.borrow().clone())?;
        let users = crate::runtime::run(async move { engine.search_people(&query).await })
            .await
            .and_then(|found| {
                found
                    .inspect_err(|error| log::warn!("people search failed: {error}"))
                    .ok()
            })?;
        let found = users
            .into_iter()
            .map(|user| Found {
                name: user
                    .display_name
                    .clone()
                    .filter(|name| !name.trim().is_empty())
                    .or_else(|| user.mail.clone())
                    .unwrap_or_else(|| user.id.clone()),
                mail: user.mail.or(user.user_principal_name),
                user_id: user.id,
            })
            .collect();
        Some(found)
    }

    /// How a meeting chat's meeting is joined when none is running: its join link, or else its
    /// organizer and tenant (Rusty Teams #1073).
    pub async fn meeting_join(&self, chat_id: &str) -> Option<teams_core::ChatMeeting> {
        let engine = self.engine.as_ref()?.borrow().clone()?;
        let chat_id = chat_id.to_owned();
        crate::runtime::run(async move { engine.meeting_join(&chat_id).await })
            .await?
            .inspect_err(|error| log::warn!("meeting link not read: {error}"))
            .ok()
            .flatten()
    }

    /// The open organization's tenant (Rusty Teams' `my_tenant_id`), for Meet now in a channel.
    pub async fn my_tenant_id(&self) -> Option<String> {
        let engine = self.engine.as_ref()?.borrow().clone()?;
        crate::runtime::run(async move { engine.my_tenant_id().await })
            .await?
            .inspect_err(|error| log::warn!("tenant not read: {error}"))
            .ok()
    }

    pub fn me(&self) -> Option<String> {
        self.store
            .meta(META_USER_ID)
            .ok()
            .flatten()
            .filter(|id| !id.is_empty())
    }

    pub fn my_name(&self) -> Option<String> {
        self.store
            .meta(META_DISPLAY_NAME)
            .ok()
            .flatten()
            .filter(|name| !name.is_empty())
    }
}

/// The loops of one organization's session, so a switch can stop them.
#[derive(Clone, Default)]
pub(crate) struct Tasks(Arc<std::sync::Mutex<TaskList>>);

#[derive(Default)]
pub(crate) struct TaskList {
    handles: Vec<tokio::task::AbortHandle>,
    /// Stopped: a task spawned now (by a loop that was still starting) stops at once.
    closed: bool,
}

impl Tasks {
    pub(crate) fn spawn<F>(&self, future: F)
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        let Ok(mut list) = self.0.lock() else {
            return;
        };
        let handle = crate::runtime::spawn(future).abort_handle();
        if list.closed {
            handle.abort();
            return;
        }
        list.handles.retain(|handle| !handle.is_finished());
        list.handles.push(handle);
    }

    pub(crate) fn abort_all(&self) {
        if let Ok(mut list) = self.0.lock() {
            list.closed = true;
            for handle in list.handles.drain(..) {
                handle.abort();
            }
        }
    }
}

fn emit(events: &EventSender, event: Event) {
    let _ = events.try_send(event);
}

fn pin_failed(pinned: bool) -> String {
    if pinned {
        gettext("Could not pin the chat")
    } else {
        gettext("Could not unpin the chat")
    }
}

fn reaction_failed() -> String {
    gettext("Could not send the reaction")
}

/// A reaction id of the rows (`like`, `yes-tone2`, a raw emoji, an org's emoji) as Rusty Teams
/// sends it, `api_reaction(&reaction_glyph(id))` in `crates/app-state/src/rows.rs`: the emoji
/// with its skin tone, which teams-core turns into the chat service's key (it refuses Teams'
/// names in a chat); ❤ with its emoji sign, which Graph wants in a channel. An org's emoji
/// stays its key.
pub(crate) fn teams_reaction(id: &str) -> String {
    let glyph = match id {
        "like" => "\u{1F44D}".to_owned(),
        "heart" => "\u{2764}".to_owned(),
        "laugh" => "\u{1F606}".to_owned(),
        "surprised" => "\u{1F62E}".to_owned(),
        "sad" => "\u{1F641}".to_owned(),
        "angry" => "\u{1F620}".to_owned(),
        other => chatsvc::reaction_glyph_for_key(other).unwrap_or_else(|| other.to_owned()),
    };
    match glyph.trim_end_matches('\u{FE0F}') {
        "\u{2764}" => "\u{2764}\u{FE0F}".to_owned(),
        bare => bare.to_owned(),
    }
}

/// Whether Teams' chat path takes the reaction: teams-core refuses one the chat service has no
/// key for (`remote.rs`, "this reaction in a chat"); channels fall back to Graph.
pub(crate) fn chat_takes_reaction(id: &str) -> bool {
    chatsvc::reaction_key(&teams_reaction(id)).is_some()
}

/// Whether a newly arrived message should become a desktop notification, and with which text.
/// Chats notify; a muted one only when the message mentions you by name, not for @everyone, as in
/// Teams (MC793965) and Rusty Teams' `build_incoming`. Channels when the message mentions
/// you, and for every post, with or without replies, where you chose so in the channel's menu or in
/// Teams (Rusty Teams' `channel_alerts`). What you wrote, also
/// under your id in another org of the account (`own_elsewhere`, Rusty Teams #889), does not.
pub fn incoming_for(
    store: &Store,
    record: &MessageRecord,
    me: Option<&str>,
    own_elsewhere: &[String],
) -> Option<Incoming> {
    let own = match record.sender_id.as_deref() {
        Some(sender) => {
            Some(sender) == me
                || own_elsewhere
                    .iter()
                    .any(|mine| mine.eq_ignore_ascii_case(sender))
        }
        // A bot or a connector; events of a chat have no sender at all.
        None if record.sender_application_id.is_some() && record.call_event_json.is_none() => false,
        None => return None,
    };
    if own || record.deleted {
        return None;
    }
    let sender = record
        .sender_name
        .clone()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| gettext("Someone"));
    let text = teams_core::call_event(record)
        .and_then(|_| crate::system_lines::line(record))
        .unwrap_or_else(|| crate::format::one_line(&teams_core::readable_text(record)));
    let text = if text.is_empty() {
        gettext("Sent a message")
    } else {
        text
    };
    let id = &record.conversation_id;
    let mentions_me = me.is_some_and(|me| {
        teams_core::mentions(record)
            .iter()
            .any(|mention| mention.user_id.as_deref() == Some(me))
    });
    if let Ok(Some(chat)) = store.chat(id) {
        if chat.muted && !mentions_me {
            return None;
        }
        let one_on_one = chat.kind.eq_ignore_ascii_case("oneOnOne");
        let (title, body) = if one_on_one {
            (sender, text)
        } else {
            (
                chat.display_title(),
                tr!("{sender}: {text}", sender = sender, text = text),
            )
        };
        return Some(Incoming {
            conversation_id: id.clone(),
            message_id: record.message_id.clone(),
            title,
            body,
            channel_mention: false,
        });
    }
    let channel = store.channel(id).ok()??;
    let reply = record.reply_to_id.is_some();
    if !mentions_me && !channel_notifies(store, record) {
        return None;
    }
    let team = store
        .team(&channel.team_id)
        .ok()
        .flatten()
        .map(|team| team.name)
        .unwrap_or_default();
    Some(Incoming {
        conversation_id: id.clone(),
        message_id: record.message_id.clone(),
        title: if mentions_me {
            tr!(
                "{sender} mentioned you in {team} > {channel}",
                sender = sender,
                team = team,
                channel = channel.name,
            )
        } else if reply {
            tr!(
                "{sender} replied in {team} > {channel}",
                sender = sender,
                team = team,
                channel = channel.name,
            )
        } else {
            tr!(
                "{sender} posted in {team} > {channel}",
                sender = sender,
                team = team,
                channel = channel.name,
            )
        },
        body: text,
        channel_mention: mentions_me,
    })
}

/// Whether you want a notification for every post of the channel, or every reply. Never for one
/// you hid, nor for what you read already, on another device too.
fn channel_notifies(store: &Store, record: &MessageRecord) -> bool {
    let id = &record.conversation_id;
    let (wanted, hidden) = match store.channel_notice(id) {
        Ok(Some(notice)) => notice,
        Ok(None) => return false,
        Err(error) => {
            log::warn!("channel notifications not read: {error}");
            return false;
        }
    };
    let read = store.channel_read_until(id).ok().flatten();
    !hidden
        && wanted.level == store::ChannelNotificationLevel::BannerAndFeed
        && (record.reply_to_id.is_none() || wanted.include_replies)
        && read.is_none_or(|until| record.created_at > until)
}

/// Writes into a part file next to the target and gives it a free name once complete, so an
/// unfinished download never looks like a file.
fn part_file(directory: &std::path::Path, name: &str) -> Result<tempfile::NamedTempFile, String> {
    std::fs::create_dir_all(directory).map_err(|error| error.to_string())?;
    let mut builder = tempfile::Builder::new();
    let prefix = format!(".{}.", crate::files::safe_file_name(name));
    builder.prefix(&prefix).suffix(".part");
    // tempfile makes 0600; a download gets the usual 0666 minus the umask.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o666));
    }
    builder
        .tempfile_in(directory)
        .map_err(|error| error.to_string())
}

fn finish_part(
    mut part: tempfile::NamedTempFile,
    directory: &std::path::Path,
    name: &str,
) -> Result<std::path::PathBuf, String> {
    loop {
        let target = directory.join(crate::files::free_name(directory, name));
        match part.persist_noclobber(&target) {
            Ok(_) => return Ok(target),
            // Taken meanwhile: the next free name.
            Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {
                part = error.file;
            }
            Err(error) => return Err(error.error.to_string()),
        }
    }
}

async fn save_file(
    engine: &teams_core::SyncEngine<graph::Graph>,
    url: &str,
    directory: &std::path::Path,
    name: &str,
    events: &async_channel::Sender<DownloadEvent>,
) -> Result<std::path::PathBuf, String> {
    use std::io::Write;
    let mut part = part_file(directory, name)?;
    {
        let file = part.as_file_mut();
        let progress = |percent| {
            let _ = events.try_send(DownloadEvent::Progress(percent));
        };
        engine
            .download_file(url, |bytes| file.write_all(bytes), progress)
            .await
            .map_err(|error| error.to_string())?;
    }
    finish_part(part, directory, name)
}

async fn demo_video() -> Result<Vec<u8>, String> {
    tokio::task::spawn_blocking(|| {
        let directory = tempfile::tempdir().map_err(|error| error.to_string())?;
        let path = directory.path().join("video.webm");
        crate::demo_video::write(&path)?;
        std::fs::read(&path).map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

/// The demo pretends to download and writes a short note, or its video, under the file's name.
async fn demo_download(
    directory: &std::path::Path,
    name: &str,
    events: &async_channel::Sender<DownloadEvent>,
) -> Result<std::path::PathBuf, String> {
    use std::io::Write;
    for step in 1..=DEMO_DOWNLOAD_STEPS {
        tokio::time::sleep(DEMO_DOWNLOAD_STEP).await;
        let _ = events
            .send(DownloadEvent::Progress(
                (u16::from(step) * 100 / u16::from(DEMO_DOWNLOAD_STEPS)) as u8,
            ))
            .await;
    }
    let mut part = part_file(directory, name)?;
    let content = if teams_core::FileKind::from_name(name) == teams_core::FileKind::Video {
        demo_video().await?
    } else {
        b"A file from the Conflux demo.\n".to_vec()
    };
    part.write_all(&content)
        .map_err(|error| error.to_string())?;
    finish_part(part, directory, name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(conversation_id: &str, mentions_json: &str) -> MessageRecord {
        MessageRecord {
            conversation_id: conversation_id.into(),
            message_id: "m1".into(),
            sender_id: Some("u1".into()),
            sender_name: Some("Mara Lind".into()),
            body_html: "<p>Lunch?</p>".into(),
            mentions_json: mentions_json.into(),
            ..MessageRecord::default()
        }
    }

    #[test]
    fn a_channel_notifies_for_posts_and_replies_where_you_chose_so() {
        use store::{ChannelNotificationLevel as Level, ChannelNotifications};
        const CHANNEL: &str = "19:channel";
        let store = Store::open_in_memory().unwrap();
        store
            .upsert_teams(&[store::TeamRecord {
                id: "team".into(),
                name: "Design".into(),
            }])
            .unwrap();
        store
            .upsert_channels(&[store::ChannelRecord {
                id: CHANNEL.into(),
                team_id: "team".into(),
                name: "Reviews".into(),
                membership_type: None,
                last_message_at: None,
                unread: false,
            }])
            .unwrap();
        let post = message(CHANNEL, "[]");
        let reply = MessageRecord {
            reply_to_id: Some("1".into()),
            ..post.clone()
        };
        let named = message(CHANNEL, r#"[{"user_id":"me","name":"Me"}]"#);
        let title = |record: &MessageRecord| {
            incoming_for(&store, record, Some("me"), &[]).map(|incoming| incoming.title)
        };
        let choose = |level, include_replies| {
            let chosen = ChannelNotifications {
                level,
                include_replies,
            };
            store.set_channel_notifications(CHANNEL, chosen).unwrap();
        };
        // As Teams begins: only what names you.
        assert_eq!((title(&post), title(&reply)), (None, None));
        choose(Level::BannerAndFeed, false);
        assert_eq!(
            title(&post).as_deref(),
            Some("Mara Lind posted in Design > Reviews")
        );
        assert_eq!(title(&reply), None);
        choose(Level::BannerAndFeed, true);
        assert_eq!(
            title(&reply).as_deref(),
            Some("Mara Lind replied in Design > Reviews")
        );
        // An alert of a bot has no person behind it.
        let alert = MessageRecord {
            sender_id: None,
            sender_application_id: Some("28:alerts".into()),
            sender_name: Some("Alerts".into()),
            ..post.clone()
        };
        assert_eq!(
            title(&alert).as_deref(),
            Some("Alerts posted in Design > Reviews")
        );
        let event = MessageRecord {
            sender_id: None,
            ..post.clone()
        };
        assert_eq!(title(&event), None);
        store.set_channel_hidden(CHANNEL, true).unwrap();
        assert_eq!(title(&post), None);
        store.set_channel_hidden(CHANNEL, false).unwrap();
        assert!(title(&post).is_some());
        store.set_team_hidden("team", true).unwrap();
        assert_eq!(title(&post), None);
        choose(Level::Off, false);
        assert!(title(&named).is_some_and(|title| title.contains("mentioned you")));
    }

    #[test]
    fn a_muted_chat_notifies_only_for_a_mention_of_you_by_name() {
        let store = Store::open_in_memory().unwrap();
        store
            .upsert_chats(&[store::ChatRecord {
                id: "19:group".into(),
                kind: "group".into(),
                title: "Team".into(),
                ..store::ChatRecord::default()
            }])
            .unwrap();
        let plain = message("19:group", "[]");
        let everyone = message(
            "19:group",
            r#"[{"user_id":null,"name":"Everyone","target_id":"19:group","group":true}]"#,
        );
        let personal = message("19:group", r#"[{"user_id":"me","name":"Me"}]"#);
        let both = message(
            "19:group",
            r#"[{"user_id":"me","name":"Me"},{"user_id":null,"name":"Everyone","target_id":"19:group","group":true}]"#,
        );
        let notifies =
            |record: &MessageRecord| incoming_for(&store, record, Some("me"), &[]).is_some();
        // Not muted: everything notifies.
        assert!(notifies(&plain) && notifies(&everyone) && notifies(&personal));
        store.set_chat_muted("19:group", true).unwrap();
        assert!(!notifies(&plain));
        assert!(!notifies(&everyone));
        assert!(notifies(&personal));
        assert!(notifies(&both));
        let incoming = incoming_for(&store, &personal, Some("me"), &[]).unwrap();
        assert_eq!(incoming.title, "Team");
        assert_eq!(incoming.body, "Mara Lind: Lunch?");
        // Without knowing who you are, nothing names you.
        assert!(incoming_for(&store, &personal, None, &[]).is_none());
    }

    #[test]
    fn what_you_wrote_under_your_id_in_another_org_does_not_notify() {
        let store = Store::open_in_memory().unwrap();
        store
            .upsert_chats(&[store::ChatRecord {
                id: "19:group".into(),
                kind: "group".into(),
                title: "Team".into(),
                ..store::ChatRecord::default()
            }])
            .unwrap();
        let mut own = message("19:group", "[]");
        own.sender_id = Some("me-at-home".into());
        let elsewhere = ["me-as-guest".to_owned(), "Me-At-Home".to_owned()];
        assert!(incoming_for(&store, &own, Some("me-as-guest"), &[]).is_some());
        assert!(incoming_for(&store, &own, Some("me-as-guest"), &elsewhere).is_none());
        let theirs = message("19:group", "[]");
        assert!(incoming_for(&store, &theirs, Some("me-as-guest"), &elsewhere).is_some());
    }

    #[test]
    fn reactions_go_to_teams_as_their_emoji() {
        // The quick reactions and the other old names.
        assert_eq!(teams_reaction("like"), "\u{1F44D}");
        assert_eq!(teams_reaction("heart"), "\u{2764}\u{FE0F}");
        assert_eq!(teams_reaction("laugh"), "\u{1F606}");
        assert_eq!(teams_reaction("surprised"), "\u{1F62E}");
        // Raw emoji, as Graph reports them, keep their skin tone; ❤ gets its emoji sign.
        assert_eq!(teams_reaction("\u{1F44D}\u{1F3FD}"), "\u{1F44D}\u{1F3FD}");
        assert_eq!(teams_reaction("\u{2764}"), "\u{2764}\u{FE0F}");
        // The chat service's keys, as the emoji picker and Teams' sync give them.
        assert_eq!(teams_reaction("yes-tone2"), "\u{1F44D}\u{1F3FC}");
        let rofl = chatsvc::reaction_key("\u{1F923}").expect("Teams has a key for it");
        assert_eq!(teams_reaction(&rofl), "\u{1F923}");
        // An org's own emoji stays its key.
        let custom = "turtle_baloon;0-nde-d2-eb18d74d0e7acd4b26c5c3ce164eb92a";
        assert_eq!(teams_reaction(custom), custom);
    }

    #[test]
    fn the_chat_path_takes_every_reaction_the_rows_send() {
        for id in [
            "like",
            "heart",
            "laugh",
            "surprised",
            "sad",
            "angry",
            "yes-tone5",
            "\u{1F44D}\u{1F3FF}",
            "\u{2764}\u{FE0F}",
            "turtle_baloon;0-nde-d2-eb18d74d0e7acd4b26c5c3ce164eb92a",
        ] {
            assert!(chat_takes_reaction(id), "{id}");
        }
        // The toned key reaches Teams, and removing it also clears the plain ones.
        assert_eq!(
            chatsvc::reaction_keys(&teams_reaction("yes-tone5")),
            ["yes-tone5", "like", "yes"]
        );
        // A name the chat service never had, as before the fix for every name.
        assert!(!chat_takes_reaction("no-such-reaction"));
    }
}
