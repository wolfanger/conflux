//! What the UI talks to. Both backends share one shape: the UI reads the local cache (`Store`)
//! directly, because those reads are fast SQLite queries, and sends everything that touches the
//! network as a [`Command`]. Changes come back as [`Event`]s on the GLib main loop.

mod browser_host;
pub mod demo;
pub mod live;

use std::collections::HashMap;
use std::sync::Arc;

use store::{MessageRecord, Store};
use tokio::sync::{mpsc, watch};

/// The sync engine once signed in; the UI reads through it what is not in the cache.
pub(crate) type EngineWatch = watch::Receiver<Option<Arc<teams_core::SyncEngine<graph::Graph>>>>;

pub const META_USER_ID: &str = "me_user_id";
pub const META_DISPLAY_NAME: &str = "me_display_name";

#[derive(Debug, Clone)]
pub enum Command {
    /// A conversation was opened: fetch what is newer than the cache.
    Open(String),
    LoadOlder(String),
    Send {
        conversation_id: String,
        markdown: String,
        /// Channel reply: the post it answers.
        thread_root_id: Option<String>,
    },
    /// New channel post.
    Post {
        channel_id: String,
        markdown: String,
    },
    MarkRead(String),
    FetchAvatars(Vec<String>),
    ShowSignIn,
    /// Sets your Teams status, or resets it with `None`.
    SetAvailability(Option<chatsvc::ForcedAvailability>),
    /// Sets your status message, or clears it with `None`.
    SetStatusNote(Option<chatsvc::StatusNote>),
    /// Follow these people's presence (user ids): read it now and keep it updated.
    WatchPresence(Vec<String>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Connection {
    Connecting,
    /// The sign-in browser window is opening or waits for the user.
    SignIn,
    Online,
    Offline(String),
    NoBrowser(String),
    /// Work Teams refused a personal Microsoft account.
    UnsupportedAccount,
}

#[derive(Debug, Clone)]
pub enum Event {
    Connection(Connection),
    SidebarChanged,
    MessagesChanged(String),
    AvatarsChanged,
    /// A new message from someone else, for a desktop notification.
    Incoming(Incoming),
    /// Sending failed: the text goes back into the composer if it is still empty.
    SendFailed {
        conversation_id: String,
        markdown: String,
        error: String,
    },
    /// Your Teams status, as Teams reports it.
    OwnStatus(chatsvc::PresenceStatus),
    /// A status change did not go through; the label says which ("Status", "Status message").
    StatusFailed(&'static str),
    /// Someone's presence changed.
    PresenceChanged,
    /// Someone calls.
    Ring(calling::IncomingRing),
    /// A ring stopped: answered here or elsewhere, declined, or the caller gave up.
    RingEnded {
        ring_id: u64,
        kind: calling::EndKind,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Incoming {
    pub conversation_id: String,
    pub message_id: String,
    pub title: String,
    pub body: String,
}

#[derive(Clone)]
pub struct Backend {
    pub store: Arc<Store>,
    commands: mpsc::UnboundedSender<Command>,
    pub demo: bool,
    pub calls: crate::calls::Calls,
    host: Option<browser_host::BrowserHost>,
    engine: Option<EngineWatch>,
    /// Keeps the demo database folder alive for the process lifetime.
    _keep: Option<Arc<tempfile::TempDir>>,
}

pub type Events = async_channel::Receiver<Event>;
pub(crate) type EventSender = async_channel::Sender<Event>;

impl Backend {
    pub fn send(&self, command: Command) {
        let _ = self.commands.send(command);
    }

    /// Stops ringing on this device and the sign-in browser, so its profile is free for the next
    /// start. Blocks briefly.
    pub fn shutdown(&self) {
        if let crate::calls::Calls::Live(launcher) = &self.calls {
            crate::runtime::runtime().block_on(launcher.stop());
        }
        if let Some(host) = &self.host {
            crate::runtime::runtime().block_on(host.stop());
        }
    }

    /// What the chat list and header show for these people (user ids): Teams' live presence,
    /// else the last one cached.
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
            if let Some(seen) = seen.filter(|seen| seen.shown != crate::status::Shown::Unknown) {
                found.insert(user_id.clone(), seen);
            }
        }
        found
    }

    /// The join link of a meeting chat's meeting, for joining when no meeting is running.
    pub async fn meeting_join_url(&self, chat_id: &str) -> Option<String> {
        let engine = self.engine.as_ref()?.borrow().clone()?;
        let chat_id = chat_id.to_owned();
        crate::runtime::run(async move { engine.meeting_join_url(&chat_id).await })
            .await?
            .inspect_err(|error| log::warn!("meeting link not read: {error}"))
            .ok()
            .flatten()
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

fn emit(events: &EventSender, event: Event) {
    let _ = events.try_send(event);
}

/// Whether a newly arrived message should become a desktop notification, and with which text.
/// Chats notify unless muted; channels only when the message mentions the user, as Teams does by
/// default (channel banners are opt-in per channel).
pub fn incoming_for(store: &Store, record: &MessageRecord, me: Option<&str>) -> Option<Incoming> {
    let sender_id = record.sender_id.as_deref()?;
    if Some(sender_id) == me || record.deleted {
        return None;
    }
    let sender = record
        .sender_name
        .clone()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| "Someone".to_owned());
    let text = crate::format::one_line(&teams_core::readable_text(record));
    let text = if text.is_empty() {
        "Sent a message".to_owned()
    } else {
        text
    };
    let id = &record.conversation_id;
    if let Ok(Some(chat)) = store.chat(id) {
        if chat.muted {
            return None;
        }
        let one_on_one = chat.kind.eq_ignore_ascii_case("oneOnOne");
        let (title, body) = if one_on_one {
            (sender, text)
        } else {
            (chat.display_title(), format!("{sender}: {text}"))
        };
        return Some(Incoming {
            conversation_id: id.clone(),
            message_id: record.message_id.clone(),
            title,
            body,
        });
    }
    let channel = store.channel(id).ok()??;
    let mentioned = me.is_some_and(|me| {
        teams_core::mentions(record)
            .iter()
            .any(|mention| mention.user_id.as_deref() == Some(me))
    });
    if !mentioned {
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
        title: format!("{sender} mentioned you in {team} > {}", channel.name),
        body: text,
    })
}
