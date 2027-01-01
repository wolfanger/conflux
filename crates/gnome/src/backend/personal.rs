//! The personal account's backend: Teams Free on `teams.live.com`. The sync is
//! `personal_sync.rs`; this is what Rusty Teams does around it for a personal account in
//! `crates/app-state/src/{app_state,outbox}.rs` and `crates/app/src/views/conversation/` (send,
//! quote, edit, delete, reactions, read receipts, profile pictures, pictures in messages and
//! presence). Every request is a page fetch in the sign-in browser's `teams.live.com` tab
//! (ADR 0031): there is no Graph and no sync engine, and the consumer tokens stay in the page.
//! What Teams Free offers beyond that (files, new chats, calls, meetings, the calendar, your own
//! status) the personal path does not do yet, and the window shows nothing for it.

use crate::i18n::{gettext, gettext_noop, tr};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chatsvc::{Realtime, RealtimeConfig, RealtimeEvent};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use session::Session;
use store::{MessageRecord, Store};
use teams_core::{Activity, Availability, ImageRef};
use tokio::sync::{mpsc, watch};

use super::browser_host::BrowserHost;
use super::live_backoff::Wakes;
use super::{Body, Command, Event, EventSender, META_DISPLAY_NAME, META_USER_ID, ReplyTo, emit};

/// The page-fetch session once it is connected.
pub(crate) type SessionWatch = watch::Receiver<Option<Session>>;

const REALTIME_RETRY: Duration = Duration::from_secs(15);
const REALTIME_RETRY_MAX: Duration = Duration::from_secs(5 * 60);
const IMAGE_CACHE_MAX_BYTES: u64 = 200 * 1024 * 1024;
const MAX_IMAGE_BYTES: usize = 20 * 1024 * 1024;
/// Marks a person without a picture (Rusty Teams' `NO_PERSONAL_PICTURE`).
const NO_PICTURE: &str = "no-picture";
const CHAT_PICTURE_PREFIX: &str = "chat-picture:";

fn not_connected() -> String {
    gettext("not connected to Teams yet")
}

fn files_unsupported() -> String {
    gettext("files cannot be sent from a personal account yet")
}

fn only_chats() -> String {
    gettext("a personal account only sends chat messages")
}

fn forward_unavailable() -> String {
    gettext("a personal account cannot forward messages yet")
}

fn reaction_failed() -> String {
    gettext("Could not send the reaction")
}

fn edit_failed() -> String {
    gettext("Could not edit the message")
}

fn delete_failed() -> String {
    gettext("Could not delete the message")
}

fn restore_failed() -> String {
    gettext("Could not restore the message")
}

/// What the window reads through the personal path outside commands: pictures in messages.
#[derive(Clone)]
pub(crate) struct Personal {
    session: SessionWatch,
    images: Option<Arc<store::ImageFileCache>>,
    without_device: WithoutDevice,
}

/// People Teams last reported Offline without a `deviceType`: their dot stays hidden (Rusty
/// Teams' `hide_offline_badge`, #1375). Kept for the session, as there.
pub(super) type WithoutDevice = Arc<Mutex<HashSet<String>>>;

impl Personal {
    pub(crate) fn new(session: SessionWatch, without_device: WithoutDevice) -> Personal {
        let directory =
            crate::paths::data_dir().join(crate::account::TeamsContext::Personal.image_directory());
        let images = store::ImageFileCache::open(&directory, IMAGE_CACHE_MAX_BYTES)
            .inspect_err(|error| log::warn!("image folder not usable: {error}"))
            .ok()
            .map(Arc::new);
        Personal {
            session,
            images,
            without_device,
        }
    }

    /// Whether Teams last reported this person Offline without naming a device.
    pub(crate) fn without_device(&self, user_id: &str) -> bool {
        self.without_device
            .lock()
            .is_ok_and(|people| people.contains(user_id))
    }

    /// The file of a picture in a message, downloaded once and then kept, as Rusty Teams'
    /// `request_personal_images`.
    pub(crate) async fn image_file(&self, image: &ImageRef) -> Option<std::path::PathBuf> {
        let cache = self.images.clone()?;
        if let Some(path) = cache.path(image.key()) {
            return Some(path);
        }
        let session = self.session.borrow().clone()?;
        let key = image.key().to_owned();
        crate::runtime::run(async move {
            download_image(&session, &cache, &key)
                .await
                .inspect_err(|error| log::debug!("personal picture not loaded: {error}"))
                .ok()
        })
        .await
        .flatten()
    }
}

/// Follows other people's presence over the personal realtime socket (Rusty Teams'
/// `start_personal_realtime`); a start that fails is tried again, waiting longer each time.
pub(super) async fn presence_loop(
    session: Session,
    store: Arc<Store>,
    events: EventSender,
    without_device: WithoutDevice,
) {
    let mut failed_starts = 0u32;
    loop {
        match Realtime::start_with(&session, RealtimeConfig::personal()).await {
            Ok(mut realtime) => {
                failed_starts = 0;
                while let Some(event) = realtime.recv().await {
                    if let RealtimeEvent::Presence(updates) = event {
                        if let Ok(mut people) = without_device.lock() {
                            note_updates(&mut people, &updates);
                        }
                        let rows = presence_rows(updates.into_iter().map(|update| {
                            (
                                update.user_id,
                                update.availability,
                                update.activity,
                                update.out_of_office,
                            )
                        }));
                        save_presence(&store, &events, &rows);
                    }
                }
                log::info!("personal realtime ended");
            }
            Err(error) => {
                failed_starts = failed_starts.saturating_add(1);
                log::info!("personal realtime did not start: {error}");
            }
        }
        let wait = super::live_backoff::doubling(REALTIME_RETRY, REALTIME_RETRY_MAX, failed_starts);
        tokio::time::sleep(super::live_backoff::jittered(wait)).await;
    }
}

/// Notes who a presence lookup reports Offline without a `deviceType`, as Rusty Teams'
/// `finish_personal_presence_request`; anyone else it reports is taken off.
fn note_devices(without_device: &mut HashSet<String>, found: &[chatsvc::presence::UserPresence]) {
    for presence in found {
        if presence.availability == "Offline" && presence.device_type.is_none() {
            without_device.insert(presence.user_id.clone());
        } else {
            without_device.remove(&presence.user_id);
        }
    }
}

/// Takes off whoever a realtime update reports other than Offline: they have a device now, so
/// their dot shows when they go Offline again. The one lookup a session makes would not.
/// An Offline update names no device, so the lookup's note stays for it.
fn note_updates(without_device: &mut HashSet<String>, updates: &[chatsvc::PresenceUpdate]) {
    for update in updates {
        if update.availability != "Offline" {
            without_device.remove(&update.user_id);
        }
    }
}

/// The presence dots' codes for what the presence service says, mapped as on the work path.
fn presence_rows(
    updates: impl IntoIterator<Item = (String, String, Option<String>, bool)>,
) -> Vec<(String, String)> {
    updates
        .into_iter()
        .map(|(user_id, availability, activity, out_of_office)| {
            let presence = teams_core::Presence {
                availability: Availability::from_service(&availability),
                activity: activity.as_deref().and_then(Activity::from_service),
                out_of_office,
            };
            (
                user_id,
                crate::status::shown_of(&presence).code().to_owned(),
            )
        })
        .collect()
}

fn save_presence(store: &Store, events: &EventSender, rows: &[(String, String)]) {
    if rows.is_empty() {
        return;
    }
    if let Err(error) = store.upsert_presences(rows, Utc::now()) {
        log::debug!("presence not saved: {error}");
        return;
    }
    emit(events, Event::PresenceChanged);
}

/// Read receipts that did not go through, retried when the chat is opened again (Rusty Teams'
/// `pending_receipts`).
type Receipts = Arc<Mutex<HashMap<String, String>>>;

/// UI commands. `ShowSignIn` and `TryAgain` work at once; the others wait until the session is
/// up, except what reaches other people, which fails at once, as on the work path.
pub(super) async fn handle_commands(
    mut commands: mpsc::UnboundedReceiver<Command>,
    session_rx: SessionWatch,
    host: BrowserHost,
    wakes: Wakes,
    store: Arc<Store>,
    events: EventSender,
    without_device: WithoutDevice,
) {
    let receipts = Receipts::default();
    // Messages go one after the other, in the order they were written, as Rusty Teams' outbox
    // sends them; everything else runs side by side.
    let (sends, mut queued) = mpsc::unbounded_channel::<(Session, Command)>();
    {
        let (store, events, receipts) = (store.clone(), events.clone(), receipts.clone());
        let without_device = without_device.clone();
        let network_back = wakes.network_back.clone();
        tokio::spawn(async move {
            while let Some((session, command)) = queued.recv().await {
                run_command(
                    &session,
                    &store,
                    &events,
                    &receipts,
                    &without_device,
                    &network_back,
                    command,
                )
                .await;
            }
        });
    }
    while let Some(command) = commands.recv().await {
        match command {
            Command::ShowSignIn => {
                host.show_sign_in();
                continue;
            }
            Command::TryAgain => {
                wakes.try_again();
                continue;
            }
            _ => {}
        }
        let session = session_rx.borrow().clone();
        let (store, events, receipts) = (store.clone(), events.clone(), receipts.clone());
        let without_device = without_device.clone();
        let network_back = wakes.network_back.clone();
        if let Some(session) = session {
            if matches!(command, Command::Send { .. }) {
                let _ = sends.send((session, command));
                continue;
            }
            tokio::spawn(async move {
                run_command(
                    &session,
                    &store,
                    &events,
                    &receipts,
                    &without_device,
                    &network_back,
                    command,
                )
                .await
            });
            continue;
        }
        match command {
            Command::Send {
                conversation_id,
                thread_root_id,
                quote_ids,
                share_in_main,
                body,
                files,
            } => emit(
                &events,
                Event::SendFailed {
                    conversation_id,
                    reply: ReplyTo {
                        thread_root_id,
                        quote_ids,
                        share_in_main,
                    },
                    body,
                    files,
                    error: not_connected(),
                },
            ),
            Command::Post {
                channel_id: conversation_id,
                body,
                files,
            } => emit(
                &events,
                Event::SendFailed {
                    conversation_id,
                    reply: ReplyTo::default(),
                    body,
                    files,
                    error: not_connected(),
                },
            ),
            Command::NewChat { body, .. } => emit(
                &events,
                Event::NewChatFailed {
                    body,
                    error: not_connected(),
                },
            ),
            Command::React { .. } | Command::Edit { .. } | Command::Delete { .. } => emit(
                &events,
                Event::Failed(tr!("Not done: {reason}", reason = not_connected())),
            ),
            Command::Forward { done, .. } => {
                let _ = done.try_send(Err(forward_unavailable()));
            }
            Command::SendVoice { done, .. } => {
                let _ = done.try_send(Err(not_connected()));
            }
            Command::MarkAllRead { done, .. } => {
                emit(
                    &events,
                    Event::Failed(tr!("Not done: {reason}", reason = not_connected())),
                );
                let _ = done.try_send(());
            }
            Command::Typing { .. } | Command::LoadOlderChats { .. } => {}
            command => {
                let mut session_rx = session_rx.clone();
                tokio::spawn(async move {
                    let session = match session_rx.wait_for(Option::is_some).await {
                        Ok(session) => session.clone().expect("session is set"),
                        Err(_) => return,
                    };
                    run_command(
                        &session,
                        &store,
                        &events,
                        &receipts,
                        &without_device,
                        &network_back,
                        command,
                    )
                    .await;
                });
            }
        }
    }
}

async fn run_command(
    session: &Session,
    store: &Store,
    events: &EventSender,
    receipts: &Receipts,
    without_device: &WithoutDevice,
    network_back: &tokio::sync::Notify,
    command: Command,
) {
    match command {
        Command::Open(id) => {
            if refresh_conversation(session, store, &id).await {
                emit(events, Event::MessagesChanged(id));
            }
        }
        Command::Send {
            conversation_id,
            body,
            thread_root_id,
            quote_ids,
            files,
            share_in_main,
        } => {
            let sent = if !files.is_empty() {
                Err(files_unsupported())
            } else if thread_root_id.is_some() {
                Err(only_chats())
            } else {
                send(session, store, &conversation_id, &body, &quote_ids).await
            };
            match sent {
                Ok(()) => {
                    emit(events, Event::MessagesChanged(conversation_id.clone()));
                    emit(events, Event::SidebarChanged);
                    // What the server made of it (Rusty Teams' `refresh_personal_conversation`).
                    if refresh_conversation(session, store, &conversation_id).await {
                        emit(events, Event::MessagesChanged(conversation_id));
                    }
                }
                Err(error) => {
                    log::warn!("message not sent: {error}");
                    emit(
                        events,
                        Event::SendFailed {
                            reply: ReplyTo {
                                thread_root_id,
                                quote_ids,
                                share_in_main,
                            },
                            conversation_id,
                            body,
                            files,
                            error: super::live::shorten(&error),
                        },
                    );
                }
            }
        }
        Command::Post {
            channel_id,
            body,
            files,
        } => emit(
            events,
            Event::SendFailed {
                reply: ReplyTo::default(),
                conversation_id: channel_id,
                body,
                files,
                error: only_chats(),
            },
        ),
        Command::NewChat { body, .. } => emit(
            events,
            Event::NewChatFailed {
                body,
                error: gettext("a personal account cannot start new chats yet"),
            },
        ),
        Command::React {
            conversation_id,
            message_id,
            reaction,
            on,
        } => {
            let messages = chatsvc::personal::messages(session);
            let done = if on {
                chatsvc::personal::set_reaction(&messages, &conversation_id, &message_id, &reaction)
                    .await
            } else {
                chatsvc::personal::unset_reaction(
                    &messages,
                    &conversation_id,
                    &message_id,
                    &reaction,
                )
                .await
            };
            match done {
                Ok(()) => change(store, events, &conversation_id, &message_id, |record| {
                    let me = store.meta(META_USER_ID).ok().flatten();
                    let name = store.meta(META_DISPLAY_NAME).ok().flatten();
                    record.reactions_json =
                        with_my_reaction(record, &reaction, on, me.as_deref(), name);
                }),
                Err(error) => {
                    log::warn!("reaction not sent: {error}");
                    emit(events, Event::Failed(reaction_failed()));
                }
            }
        }
        Command::Edit {
            conversation_id,
            message_id,
            body,
        } => {
            let preserved = stored_message(store, &conversation_id, &message_id)
                .as_ref()
                .map(teams_core::edit_preserved)
                .unwrap_or_default();
            let (text, mentions) = match teams_core::personal_mentions(&body.html, &body.mentions) {
                Ok(placed) => placed,
                Err(error) => {
                    log::warn!("message not edited: {error}");
                    emit(events, Event::Failed(edit_failed()));
                    return;
                }
            };
            let (html, quoted) = edit_html(&preserved, &text);
            let messages = chatsvc::personal::messages(session);
            match chatsvc::personal::edit_html_with_quotes(
                &messages,
                &conversation_id,
                &message_id,
                &html,
                quoted.as_deref(),
                Some(&mentions),
            )
            .await
            {
                Ok(()) => change(store, events, &conversation_id, &message_id, |record| {
                    record.body_html = preserved.wrap_body_html(&text);
                    record.edited_at = Some(Utc::now());
                }),
                Err(error) => {
                    log::warn!("message not edited: {error}");
                    emit(events, Event::Failed(edit_failed()));
                }
            }
        }
        Command::Delete {
            conversation_id,
            message_id,
            undo,
        } => {
            let messages = chatsvc::personal::messages(session);
            let done = if undo {
                chatsvc::personal::undelete_message(&messages, &conversation_id, &message_id).await
            } else {
                chatsvc::personal::delete_message(&messages, &conversation_id, &message_id).await
            };
            match done {
                Ok(()) => change(store, events, &conversation_id, &message_id, |record| {
                    record.deleted = !undo;
                }),
                Err(error) => {
                    log::warn!("delete not done: {error}");
                    let text = if undo {
                        restore_failed()
                    } else {
                        delete_failed()
                    };
                    emit(events, Event::Failed(text.to_owned()));
                }
            }
        }
        Command::MarkRead(id) => mark_read(session, store, events, receipts, &id).await,
        // A personal account has no channels.
        Command::MarkAllRead { chat_ids, done, .. } => {
            for id in chat_ids {
                mark_read(session, store, events, receipts, &id).await;
            }
            emit(events, Event::SidebarChanged);
            let _ = done.try_send(());
        }
        Command::FetchAvatars(keys) => {
            for key in keys {
                fetch_avatar(session, store, &key).await;
            }
            emit(events, Event::AvatarsChanged);
        }
        Command::WatchPresence(user_ids) => {
            let transport = chatsvc::personal::PersonalCookieTransport::new(session);
            // The window asks for each person once: a failed read is tried again here.
            let mut failures = 0u32;
            let found = loop {
                match chatsvc::personal::presences(&transport, &user_ids).await {
                    Ok(found) => break found,
                    Err(error) => {
                        failures = failures.saturating_add(1);
                        log::info!("personal presence not read (try {failures}): {error}");
                        if !super::live_backoff::presence_pause(failures, network_back, events)
                            .await
                        {
                            return;
                        }
                    }
                }
            };
            if let Ok(mut people) = without_device.lock() {
                note_devices(&mut people, &found);
            }
            let rows = presence_rows(found.into_iter().map(|presence| {
                (
                    presence.user_id,
                    presence.availability,
                    presence.activity,
                    presence.out_of_office,
                )
            }));
            save_presence(store, events, &rows);
        }
        Command::SendVoice {
            conversation_id,
            clip,
            done,
        } => {
            let outcome = send_voice(session, store, &conversation_id, &clip).await;
            if outcome.is_ok() {
                emit(events, Event::MessagesChanged(conversation_id.clone()));
                emit(events, Event::SidebarChanged);
            }
            let sent = outcome.is_ok();
            let _ = done.try_send(outcome.map_err(|error| {
                log::warn!("voice message not sent: {error}");
                super::live::shorten(&error)
            }));
            if sent && refresh_conversation(session, store, &conversation_id).await {
                emit(events, Event::MessagesChanged(conversation_id));
            }
        }
        // The window offers no Forward here (`Capabilities::forward`).
        Command::Forward { done, .. } => {
            let _ = done.try_send(Err(forward_unavailable()));
        }
        // The window offers none of these for a personal account.
        Command::SetAvailability(_) => {
            emit(events, Event::StatusFailed(gettext_noop("Status failed")))
        }
        Command::SetStatusNote(_) => emit(
            events,
            Event::StatusFailed(gettext_noop("Status message failed")),
        ),
        Command::LoadAutomaticReplies { done } => {
            let _ = done.try_send(Err(super::automatic_replies_load_failed()));
        }
        Command::SetAutomaticReplies { done, .. } => {
            let _ = done.try_send(Err(super::automatic_replies_save_failed()));
        }
        Command::LoadOlder {
            conversation_id,
            loaded,
        } => {
            let gap = || super::history::gap(store, &conversation_id);
            let before = gap();
            let written = super::personal_sync::load_older(session, store, &conversation_id).await;
            let changed = written
                .as_ref()
                .is_ok_and(|written| !written.added.is_empty() || !written.updated.is_empty());
            if changed || gap() != before {
                emit(events, Event::MessagesChanged(conversation_id));
            }
            match written {
                Ok(written) => {
                    if let Some(loaded) = loaded {
                        let _ = loaded.try_send(written.added.len());
                    }
                }
                Err(error) => log::warn!("older personal messages not loaded: {error}"),
            }
        }
        Command::Team { reply, .. } => {
            let _ = reply.try_send(Err(only_chats()));
        }
        Command::ChangeChat { reply, .. } => {
            let _ = reply.try_send(Err(only_chats()));
        }
        Command::MayChangePicture(reply) => {
            let _ = reply.try_send(Err(only_chats()));
        }
        Command::ChangeOwnPicture { reply, .. } => {
            let _ = reply.try_send(Err(only_chats()));
        }
        Command::FollowThread { done, .. } => {
            let _ = done.try_send(Err(only_chats()));
        }
        Command::OpenThread { .. }
        | Command::LoadOlderChats { .. }
        | Command::Typing { .. }
        | Command::MarkActivityRead(_)
        | Command::MarkAllActivityRead
        | Command::SetReadReceipts { .. }
        | Command::PinChat { .. }
        | Command::ListChat { .. }
        | Command::ShowSignIn
        | Command::TryAgain => {}
    }
}

fn stored_message(store: &Store, conversation_id: &str, message_id: &str) -> Option<MessageRecord> {
    store
        .messages_by_id(conversation_id, &[message_id.to_owned()])
        .ok()?
        .remove(message_id)
}

/// Changes a stored message after Teams took the change, and redraws it.
fn change(
    store: &Store,
    events: &EventSender,
    conversation_id: &str,
    message_id: &str,
    edit: impl FnOnce(&mut MessageRecord),
) {
    let Some(mut record) = stored_message(store, conversation_id, message_id) else {
        return;
    };
    edit(&mut record);
    if store.upsert_messages(std::slice::from_ref(&record)).is_ok() {
        emit(events, Event::MessagesChanged(conversation_id.to_owned()));
    }
}

/// The message's reactions with yours added (`on`) or taken back.
fn with_my_reaction(
    record: &MessageRecord,
    reaction: &str,
    on: bool,
    me: Option<&str>,
    my_name: Option<String>,
) -> String {
    let mut list = teams_core::reactions(record);
    list.retain(|info| !(info.reaction_type == reaction && info.user_id.as_deref() == me));
    if on {
        list.push(teams_core::ReactionInfo {
            reaction_type: reaction.to_owned(),
            user_id: me.map(str::to_owned),
            user_name: my_name,
            created_at: Some(Utc::now()),
        });
    }
    serde_json::to_string(&list).unwrap_or_default()
}

/// Your display name for a posted message (`imdisplayname`); "Me" until the sync read it, as
/// Rusty Teams' `deliver_personal`. Not translated: Teams sends it to the others in the chat and
/// the cache stores it as the sender's name.
fn my_display_name(store: &Store) -> String {
    let name = super::personal_sync::my_display_name(store);
    if name.is_empty() {
        "Me".to_owned()
    } else {
        name
    }
}

/// A recording to the chat, as Rusty Teams' `send_voice`: uploaded first, then posted as a card.
async fn send_voice(
    session: &Session,
    store: &Store,
    conversation_id: &str,
    clip: &calling::voice_recording::VoiceClip,
) -> Result<(), String> {
    let name = my_display_name(store);
    let uploaded = chatsvc::personal::upload_voice(
        session,
        conversation_id,
        &clip.bytes,
        teams_core::VOICE_FILE_NAME,
    )
    .await
    .map_err(|error| error.to_string())?;
    let post =
        teams_core::VoicePost::new(&teams_core::voice_card_id(), &uploaded.url, clip.seconds);
    let properties = serde_json::json!({"formatVariant": "TEAMS", "cards": post.cards});
    let message_id = chatsvc::personal::post_html_message_with_properties(
        &chatsvc::personal::messages(session),
        conversation_id,
        &post.html,
        &name,
        &properties,
    )
    .await
    .map_err(|error| error.to_string())?;
    let me = store.meta(META_USER_ID).ok().flatten().unwrap_or_default();
    // Sent is sent: when the cache fails, the next sync brings the message.
    if let Some(record) = post
        .message(&message_id, (&me, &name))
        .and_then(|message| teams_core::message_record(conversation_id, &message))
    {
        let _ = store.upsert_messages(&[record]);
    }
    Ok(())
}

/// Sends through the page-fetch session, as Rusty Teams' `deliver_personal`: a chat message or a
/// quote reply (no files, no @mentions), stored at once so it shows without waiting for a sync.
async fn send(
    session: &Session,
    store: &Store,
    conversation_id: &str,
    body: &Body,
    quote_ids: &[String],
) -> Result<(), String> {
    let display_name = my_display_name(store);
    let quoted: Vec<MessageRecord> = quote_ids
        .iter()
        .filter_map(|id| stored_message(store, conversation_id, id))
        .collect();
    // No @mentions: the window offers none for a personal account.
    let html = with_quotes(&quoted, &body.html);
    let properties = message_properties(&quoted);
    let messages = chatsvc::personal::messages(session);
    let message_id = chatsvc::personal::post_html_message_with_properties(
        &messages,
        conversation_id,
        &html,
        &display_name,
        &properties,
    )
    .await
    .map_err(|error| error.to_string())?;
    let created_at = message_id
        .parse::<i64>()
        .ok()
        .and_then(DateTime::<Utc>::from_timestamp_millis)
        .unwrap_or_else(Utc::now);
    let me = store.meta(META_USER_ID).ok().flatten();
    let record = MessageRecord {
        conversation_id: conversation_id.to_owned(),
        message_id,
        sender_id: me.clone(),
        sender_name: Some(display_name.clone()),
        created_at,
        body_html: html,
        links_json: "[]".to_owned(),
        ..MessageRecord::default()
    };
    store
        .upsert_messages(std::slice::from_ref(&record))
        .map_err(|error| error.to_string())?;
    let preview = crate::format::one_line(&teams_core::readable_text(&record));
    let _ = store.update_chat_preview(
        conversation_id,
        created_at,
        &store::ChatPreview {
            text: Some(&preview),
            sender_id: me.as_deref(),
            sender_name: Some(&display_name),
            deleted: false,
        },
        false,
    );
    Ok(())
}

/// The quoted messages above the text, as Rusty Teams' `with_personal_quote`.
fn with_quotes(quoted: &[MessageRecord], html: &str) -> String {
    let quotes = quoted.iter().map(|record| {
        teams_core::quote_html(&teams_core::QuoteInfo {
            message_id: record.message_id.clone(),
            preview: teams_core::readable_text(record),
            sender_name: record.sender_name.clone(),
        })
    });
    quotes.chain([html.to_owned()]).collect()
}

/// The properties of a posted message, as Rusty Teams' `personal_message_properties`: a quote
/// names its message in `qtdMsgs`, as the work client does.
fn message_properties(quoted: &[MessageRecord]) -> Value {
    let quoted: Vec<Value> = quoted
        .iter()
        .map(|record| {
            let sender = record
                .sender_id
                .as_deref()
                .map(chatsvc::personal::mri_for_user_id)
                .unwrap_or_default();
            let time = record.created_at.timestamp_millis();
            json!({"messageId": record.message_id, "sender": sender, "time": time})
        })
        .collect();
    json!({
        "importance": null,
        "links": "[]",
        "mentions": "[]",
        "onbehalfof": null,
        "files": "[]",
        "qtdMsgs": Value::Array(quoted).to_string(),
        "formatVariant": "TEAMS",
    })
}

/// An edit keeps the message's quotes, cards and pictures: the body Teams gets and the
/// `qtdMsgs` its quotes need, as Rusty Teams' `personal_edit_html` (#748). The cached copy keeps
/// the attachment tags instead ([`teams_core::EditPreserved::wrap_body_html`]), so it shows each
/// quote once.
fn edit_html(preserved: &teams_core::EditPreserved, html: &str) -> (String, Option<String>) {
    let (mut body, quoted) =
        teams_core::chatsvc_kept_html(&preserved.kept, &preserved.quote_html, "8:live:");
    body.push_str(&preserved.with_media(html));
    (body, quoted)
}

/// The conversation's newest messages into the store, with where older pages go on; whether any
/// came. Without the latter, the sync would find the newest message stored and never see that the
/// ones between it and the older cache are missing.
async fn refresh_conversation(session: &Session, store: &Store, conversation_id: &str) -> bool {
    let transport = chatsvc::personal::PersonalCookieTransport::new(session);
    let page = match chatsvc::personal::fetch_messages_page(&transport, conversation_id, None).await
    {
        Ok(page) => page,
        Err(error) => {
            log::debug!("personal conversation not refreshed: {error}");
            return false;
        }
    };
    let records = super::personal_sync::page_records(conversation_id, &page);
    !records.is_empty()
        && super::personal_sync::store_newest_page(store, conversation_id, &page, &records).is_ok()
}

/// The chat is read here: its unread mark goes, and Teams hears it through the conversation's
/// `consumptionhorizon` (Rusty Teams' `mark_chat_read` on the personal path). A receipt that did
/// not go through is tried again on the next open.
async fn mark_read(
    session: &Session,
    store: &Store,
    events: &EventSender,
    receipts: &Receipts,
    conversation_id: &str,
) {
    let Some(chat) = store.chat(conversation_id).ok().flatten() else {
        return;
    };
    let now = Utc::now();
    let was_unread = chat.unread;
    let last_message_at = chat.last_message_at.unwrap_or(now);
    if store.mark_chat_read(conversation_id, now).is_ok() && was_unread {
        emit(events, Event::SidebarChanged);
    }
    let horizon = {
        let mut pending = receipts.lock().unwrap_or_else(|error| error.into_inner());
        if was_unread {
            Some(chatsvc::read_horizon::read_up_to(last_message_at, now))
        } else {
            pending.remove(conversation_id)
        }
    };
    let Some(horizon) = horizon else {
        return;
    };
    match chatsvc::personal::set_read_horizon(session, conversation_id, &horizon).await {
        Ok(()) => {}
        Err(error) => {
            log::debug!("personal read receipt not sent: {error}");
            receipts
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .insert(conversation_id.to_owned(), horizon);
        }
    }
}

/// A profile picture (or a group chat's picture) into the store; a person without one is marked,
/// so the window does not ask again (Rusty Teams' personal `request_avatars`).
async fn fetch_avatar(session: &Session, store: &Store, key: &str) {
    let result = match key.strip_prefix(CHAT_PICTURE_PREFIX) {
        Some(url) => chatsvc::personal::download_image(session, url).await,
        None => chatsvc::personal::download_avatar(session, key).await,
    };
    let record = match result {
        Ok(image) if !image.bytes.is_empty() => store::AvatarRecord {
            user_id: key.to_owned(),
            bytes: Some(image.bytes),
            content_type: image.content_type,
            fetched_at: Utc::now(),
        },
        Ok(_)
        | Err(chatsvc::Error::Session(session::Error::Api {
            status: 400 | 404, ..
        })) => store::AvatarRecord {
            user_id: key.to_owned(),
            bytes: None,
            content_type: NO_PICTURE.to_owned(),
            fetched_at: Utc::now(),
        },
        Err(error) => {
            log::debug!("personal profile picture not loaded: {error}");
            return;
        }
    };
    let _ = store.upsert_avatar(&record);
}

fn public_http_client() -> Result<&'static reqwest::Client, String> {
    static CLIENT: std::sync::OnceLock<Result<reqwest::Client, String>> =
        std::sync::OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .timeout(Duration::from_secs(20))
                .redirect(reqwest::redirect::Policy::limited(5))
                .build()
                .map_err(|error| error.to_string())
        })
        .as_ref()
        .map_err(Clone::clone)
}

/// Rusty Teams' `download_personal_image`: a picture sent in Teams through the page, a public one
/// (a GIF, Teams' emoticons) over plain HTTP, kept in the picture folder.
async fn download_image(
    session: &Session,
    cache: &store::ImageFileCache,
    key: &str,
) -> Result<std::path::PathBuf, String> {
    let is_clip = url::Url::parse(key).is_ok_and(|url| url.path().ends_with("/views/video"));
    let (bytes, content_type) = if is_clip && chatsvc::personal::personal_image_url(key).is_some() {
        // A clip sent in Teams can be large: on a queue of its own it does not hold up sync.
        let bytes = chatsvc::personal::media::download_file(session, key)
            .await
            .map_err(|error| error.to_string())?;
        (bytes, String::new())
    } else if chatsvc::personal::personal_image_url(key).is_some() {
        let image = chatsvc::personal::download_image(session, key)
            .await
            .map_err(|error| error.to_string())?;
        (image.bytes, image.content_type)
    } else if let Some(external_url) = teams_core::external_image_url(key).or_else(|| {
        key.starts_with(chatsvc::teams_cdn::EMOTICON_BASE_URL)
            .then(|| key.to_owned())
    }) {
        let client = public_http_client()?;
        let mut response = client
            .get(&external_url)
            .send()
            .await
            .map_err(|error| error.to_string())?
            .error_for_status()
            .map_err(|error| error.to_string())?;
        if response
            .content_length()
            .is_some_and(|length| length > MAX_IMAGE_BYTES as u64)
        {
            return Err("picture too large".to_owned());
        }
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|error| error.to_string())? {
            if bytes.len() + chunk.len() > MAX_IMAGE_BYTES {
                return Err("picture too large".to_owned());
            }
            bytes.extend_from_slice(&chunk);
        }
        (bytes, content_type)
    } else {
        return Err("not a picture the personal path can load".to_owned());
    };
    if bytes.is_empty() {
        return Err("empty picture".to_owned());
    }
    cache
        .put(key, &bytes, image_extension(&content_type, &bytes))
        .map_err(|error| error.to_string())
}

/// Rusty Teams' `personal_image_extension`.
fn image_extension(content_type: &str, bytes: &[u8]) -> &'static str {
    let media_type = content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    match media_type.as_str() {
        "image/png" => "png",
        "image/jpeg" | "image/jpg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        _ if bytes.starts_with(b"\x89PNG\r\n\x1a\n") => "png",
        _ if bytes.starts_with(b"\xFF\xD8\xFF") => "jpg",
        _ if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") => "gif",
        _ if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" => "webp",
        _ => "bin",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(id: &str, sender: &str, html: &str) -> MessageRecord {
        MessageRecord {
            conversation_id: "19:chat".into(),
            message_id: id.into(),
            sender_id: Some(sender.into()),
            sender_name: Some("Ana".into()),
            created_at: DateTime::<Utc>::from_timestamp_millis(1_700_000_000_000).unwrap(),
            body_html: html.into(),
            ..MessageRecord::default()
        }
    }

    #[test]
    fn a_quote_names_its_message_in_the_properties_as_teams_writes_them() {
        let quoted = record("1700", "quoted.ana", "<p>Lunch?</p>");
        let properties = message_properties(std::slice::from_ref(&quoted));
        let quoted: Value = serde_json::from_str(properties["qtdMsgs"].as_str().unwrap()).unwrap();
        assert_eq!(quoted[0]["messageId"], "1700");
        assert_eq!(quoted[0]["sender"], "8:live:quoted.ana");
        assert_eq!(quoted[0]["time"], 1_700_000_000_000_i64);
        assert_eq!(properties["mentions"], "[]");
        assert_eq!(properties["files"], "[]");
        assert_eq!(properties["formatVariant"], "TEAMS");
        let plain = message_properties(&[]);
        assert_eq!(plain["qtdMsgs"], "[]");
        assert!(plain["importance"].is_null());
    }

    #[test]
    fn your_name_is_me_until_the_sync_reads_it() {
        let store = Store::open_in_memory().unwrap();
        assert_eq!(my_display_name(&store), "Me");
    }

    #[test]
    fn several_quotes_go_above_the_text_in_their_order() {
        let quoted = [
            record("1700", "ana", "<p>Lunch?</p>"),
            record("1800", "ben", "<p>Where?</p>"),
        ];
        let html = with_quotes(&quoted, "<p>Noon, downstairs</p>");
        let at = |text: &str| html.find(text).expect(text);
        assert!(at("Lunch?") < at("Where?") && at("Where?") < at("Noon"));
        let properties = message_properties(&quoted);
        let named: Value = serde_json::from_str(properties["qtdMsgs"].as_str().unwrap()).unwrap();
        assert_eq!(named[1]["messageId"], "1800");
    }

    #[test]
    fn a_quote_goes_above_the_text() {
        let quoted = record("1700", "ana", "<p>Lunch?</p>");
        let html = with_quotes(std::slice::from_ref(&quoted), "<p>Yes!</p>");
        assert!(html.ends_with("<p>Yes!</p>"));
        assert!(html.contains("Lunch?"));
        assert_eq!(with_quotes(&[], "<p>Yes!</p>"), "<p>Yes!</p>");
    }

    #[test]
    fn an_edit_keeps_the_pictures_of_the_message() {
        let original = record(
            "1",
            "me",
            "<p>Look</p><p><img src=\"https://example.com/a.png\" itemtype=\"http://schema.skype.com/AMSImage\"></p>",
        );
        let (edited, quoted) = edit_html(
            &teams_core::edit_preserved(&original),
            "<p>Look at this</p>",
        );
        assert!(edited.starts_with("<p>Look at this</p>"));
        assert!(edited.contains("<img"));
        assert_eq!(quoted, None);
        assert_eq!(
            edit_html(&Default::default(), "<p>x</p>"),
            ("<p>x</p>".to_owned(), None)
        );
    }

    /// Rusty Teams' `personal_reply_edits_keep_one_quote_locally_and_on_the_wire` (#748): an
    /// inline quote and a quote attachment both stay one quote, in the cache and for Teams.
    #[test]
    fn an_edited_reply_keeps_one_quote_in_the_cache_and_for_teams() {
        let inline = r#"<blockquote itemtype="http://schema.skype.com/Reply" itemid="42"><strong itemprop="mri" itemid="8:live:ada">Ada</strong><p itemprop="preview">hi</p></blockquote>"#;
        let reference = r#"[{"content_type":"messageReference","id":"42","content":"{\"messageId\":\"42\",\"messagePreview\":\"hi\",\"messageSender\":{\"user\":{\"id\":\"ada\",\"displayName\":\"Ada\"}}}","quote":{"message_id":"42","preview":"hi","sender_name":"Ada"}}]"#;
        for (body, attachments) in [
            (inline, "[]"),
            (r#"<attachment id="42"></attachment>"#, reference),
        ] {
            let mut cached = record("1", "me", &format!("{body}old"));
            cached.attachments_json = attachments.into();
            let preserved = teams_core::edit_preserved(&cached);
            cached.body_html = preserved.wrap_body_html("changed");
            let quotes = teams_core::message_spans(&cached)
                .into_iter()
                .filter(|span| matches!(span, teams_core::Span::Quote { .. }))
                .count();
            assert_eq!(quotes, 1);
            let (html, quoted) = edit_html(&preserved, "changed");
            assert!(html.ends_with("</blockquote>changed"));
            assert!(html.contains(r#"itemid="8:live:ada""#));
            assert!(!html.contains("<attachment"));
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&quoted.unwrap()).unwrap(),
                serde_json::json!([{"messageId":"42","sender":"8:live:ada","time":42}])
            );
        }
    }

    #[test]
    fn a_reaction_is_added_once_and_taken_back() {
        let mut message = record("1", "ana", "<p>Hi</p>");
        message.reactions_json = with_my_reaction(&message, "like", true, Some("me"), None);
        message.reactions_json = with_my_reaction(&message, "like", true, Some("me"), None);
        assert_eq!(teams_core::reactions(&message).len(), 1);
        message.reactions_json = with_my_reaction(&message, "like", false, Some("me"), None);
        assert!(teams_core::reactions(&message).is_empty());
    }

    #[test]
    fn only_offline_without_a_device_is_noted() {
        let presence = |user_id: &str, availability: &str, device_type: Option<&str>| {
            chatsvc::presence::UserPresence {
                user_id: user_id.to_owned(),
                availability: availability.to_owned(),
                activity: None,
                out_of_office: false,
                last_active_at: None,
                device_type: device_type.map(str::to_owned),
            }
        };
        let mut without_device = HashSet::new();
        note_devices(
            &mut without_device,
            &[
                presence("never", "Offline", None),
                presence("phone", "Offline", Some("Mobile")),
                presence("here", "Available", None),
            ],
        );
        assert_eq!(without_device, HashSet::from(["never".to_owned()]));
        // A later lookup that names a device shows the dot again.
        note_devices(
            &mut without_device,
            &[presence("never", "Offline", Some("Web"))],
        );
        assert!(without_device.is_empty());
    }

    #[test]
    fn a_realtime_update_other_than_offline_shows_the_dot_again() {
        let update = |user_id: &str, availability: &str| chatsvc::PresenceUpdate {
            user_id: user_id.to_owned(),
            availability: availability.to_owned(),
            activity: None,
            out_of_office: false,
        };
        let mut without_device = HashSet::from(["ann".to_owned(), "bob".to_owned()]);
        note_updates(&mut without_device, &[update("ann", "Offline")]);
        assert_eq!(without_device.len(), 2);
        note_updates(&mut without_device, &[update("ann", "Available")]);
        assert_eq!(without_device, HashSet::from(["bob".to_owned()]));
        // Offline later, with the device Teams now knows: the dot stays.
        note_updates(&mut without_device, &[update("ann", "Offline")]);
        assert_eq!(without_device, HashSet::from(["bob".to_owned()]));
    }

    #[test]
    fn presence_maps_as_on_the_work_path() {
        let rows = presence_rows([
            ("a".to_owned(), "Available".to_owned(), None, false),
            (
                "b".to_owned(),
                "Away".to_owned(),
                Some("OutOfOffice".to_owned()),
                false,
            ),
            ("c".to_owned(), "DoNotDisturb".to_owned(), None, false),
            ("d".to_owned(), "Available".to_owned(), None, true),
        ]);
        assert_eq!(
            rows,
            [
                ("a".to_owned(), "Available".to_owned()),
                ("b".to_owned(), "OutOfOffice".to_owned()),
                ("c".to_owned(), "DoNotDisturb".to_owned()),
                ("d".to_owned(), "OutOfOffice".to_owned()),
            ]
        );
    }

    #[test]
    fn a_picture_keeps_its_type() {
        assert_eq!(image_extension("image/PNG; charset=binary", b""), "png");
        assert_eq!(image_extension("", b"GIF89a..."), "gif");
        assert_eq!(
            image_extension("application/octet-stream", b"\xFF\xD8\xFF\xE0"),
            "jpg"
        );
        assert_eq!(image_extension("", b"RIFF0000WEBPVP8 "), "webp");
        assert_eq!(image_extension("", b"text"), "bin");
    }
}
