//! `--demo`: a throwaway cache filled with made-up chats and channels. Nothing goes to the
//! network. Messages sent in the Echo bot chat get an answer, and one colleague writes a little
//! after start, so notifications can be tried. The account is also a guest in two more
//! organizations: Northwind Traders, with chats of its own and two unread in the switcher, and
//! Fabrikam, which asks for a new sign-in.
//!
//! `--demo-personal` is the demo as a personal Microsoft account (Rusty Teams' `seed_personal`):
//! the same people's chats with no files, bots or meetings, and no teams, organizations,
//! activity or calendar, which the personal path does not have.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use chrono::{DateTime, Duration as Span, Local, TimeZone, Utc};
use store::{
    ChannelRecord, ChatPreview, ChatRecord, MemberRecord, MessageImportance, MessageRecord, Store,
    TeamRecord,
};
use tokio::sync::mpsc;

use super::{
    Backend, Command, Connection, Event, EventSender, Events, Tasks, chat_takes_reaction, emit,
    incoming_for, reaction_failed,
};
use crate::account::TeamsContext;
use crate::attachment::Attachment;
use crate::i18n::gettext;
use crate::orgs::{Org, Orgs};

pub const ME: &str = "demo-me";
const MY_NAME: &str = "Sam Sample";
pub const MY_EMAIL: &str = "sam@demo.example";
const ECHO_CHAT: &str = "demo-chat-echo";
/// Teams' Echo bot: its chat starts the test call, as in Teams.
const ECHO_BOT: &str = crate::calls::ECHO_MRI;
const SURPRISE_CHAT: &str = "demo-chat-release";
const SURPRISE_DELAY: Duration = Duration::from_secs(20);
/// Echo Bot "types" this long before it answers, so the typing line shows in the demo.
const ECHO_DELAY: Duration = Duration::from_millis(2500);

/// The channel laid out as threads.
const THREADS_CHANNEL: &str = "demo-ch-design-reviews";

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// The messages a demo receipt looks through after yours.
const RECEIPT_WINDOW: usize = 200;

/// Who has seen your message in a demo chat. Rusty Teams' demo reads every message but the
/// newest (`read_message_ids`); here those who wrote after it have seen it, when they wrote, so
/// the Echo Bot's reply makes yours "Seen" and a group chat names who saw it.
pub(super) fn receipt(store: &Store, record: &MessageRecord) -> teams_core::ReceiptState {
    let chat = store.chat(&record.conversation_id).ok().flatten();
    let (Some(chat), Some(ME), false) = (chat, record.sender_id.as_deref(), record.deleted) else {
        return teams_core::ReceiptState::Unknown;
    };
    // Teams keeps no read horizons in meeting chats: Rusty Teams' `sent_only`.
    if chat.kind == "meeting" {
        return teams_core::ReceiptState::Sent;
    }
    let later = store
        .messages(&record.conversation_id, None, RECEIPT_WINDOW)
        .unwrap_or_default();
    let mut readers: Vec<teams_core::ReceiptReader> = Vec::new();
    for message in later.iter().filter(|message| {
        message.created_at > record.created_at && message.sender_id.as_deref() != Some(ME)
    }) {
        let name = message.sender_name.clone().unwrap_or_default();
        if !readers.iter().any(|reader| reader.name == name) {
            readers.push(teams_core::ReceiptReader {
                name,
                at: message.created_at,
            });
        }
    }
    if readers.is_empty() {
        return teams_core::ReceiptState::Sent;
    }
    let others = chat
        .members
        .iter()
        .filter(|member| member.user_id.as_deref() != Some(ME))
        .count();
    teams_core::ReceiptState::Read {
        total_others: others.max(readers.len()),
        readers,
    }
}

/// Jonas joins a call a few seconds after the chat list asks, so the dot changes live.
static JONAS_IN_CALL: AtomicBool = AtomicBool::new(false);
const PRESENCE_CHANGE: Duration = Duration::from_secs(6);

/// The demo people's presence: Priya available, Jonas available then in a call, Mei away, Tomás
/// out of office.
pub fn presence(user_id: &str) -> Option<crate::status::Seen> {
    use teams_core::{Activity, Availability, Presence};
    let (availability, activity) = match user_id {
        "demo-priya" => (Availability::Available, None),
        "demo-jonas" if JONAS_IN_CALL.load(Ordering::Relaxed) => {
            (Availability::Busy, Some(Activity::InACall))
        }
        "demo-jonas" => (Availability::Available, None),
        "demo-mei" => (Availability::Away, None),
        "demo-tomas" => (Availability::Offline, Some(Activity::OutOfOffice)),
        _ => return None,
    };
    Some(crate::status::seen_live(&Presence {
        availability,
        activity,
        out_of_office: matches!(activity, Some(Activity::OutOfOffice)),
    }))
}

/// Tenant ids look like GUIDs, as `orgs::Orgs` asks of a guest org.
pub const HOME_ORG: &str = "0c0de000-0000-4000-8000-000000000001";
pub const NORTHWIND_ORG: &str = "0c0de000-0000-4000-8000-000000000002";
pub const FABRIKAM_ORG: &str = "0c0de000-0000-4000-8000-000000000003";
const NORTHWIND_CHATS: [&str; 2] = ["demo-nw-chat-olivia", "demo-nw-chat-suppliers"];

/// Contoso is home; the account is a guest in the other two.
pub fn org_list() -> Vec<Org> {
    let org = |id: &str, name: &str, guest| Org {
        id: id.to_owned(),
        name: name.to_owned(),
        guest,
        member: false,
    };
    vec![
        org(HOME_ORG, "Contoso", false),
        org(NORTHWIND_ORG, "Northwind Traders", true),
        org(FABRIKAM_ORG, "Fabrikam", true),
    ]
}

/// The demo's folder: one cache per organization, kept until the demo ends.
fn folder() -> std::io::Result<Arc<tempfile::TempDir>> {
    static FOLDER: OnceLock<Arc<tempfile::TempDir>> = OnceLock::new();
    if let Some(folder) = FOLDER.get() {
        return Ok(folder.clone());
    }
    let folder = tempfile::Builder::new()
        .prefix(&format!("{}-demo-", crate::PROJECT))
        .tempdir()?;
    Ok(FOLDER.get_or_init(|| Arc::new(folder)).clone())
}

pub fn start(orgs: &Orgs, context: TeamsContext) -> std::io::Result<(Backend, Events)> {
    let (events, event_receiver) = async_channel::unbounded();
    let backend = match context {
        TeamsContext::Work => start_org(orgs, events)?,
        TeamsContext::Personal => start_personal(events)?,
    };
    Ok((backend, event_receiver))
}

/// A personal account: one cache, no organizations, nothing that asks for a sign-in.
fn start_personal(events: EventSender) -> std::io::Result<Backend> {
    let path = folder()?.path().join(crate::account::PERSONAL_DATABASE);
    let store = Store::open(&path).map_err(|error| std::io::Error::other(error.to_string()))?;
    seed_personal(&store);
    emit(&events, Event::Connection(Connection::Online));
    let mut backend = run_home(Arc::new(store), events, true);
    backend.context = TeamsContext::Personal;
    Ok(backend)
}

/// Another organization's cache, seeded on its first visit; switching back finds it as it was.
pub(super) fn switch(backend: &Backend, orgs: &Orgs) -> std::io::Result<(Backend, Events)> {
    let store = open_store(orgs)?;
    backend.tasks.abort_all();
    backend.events.close();
    let (events, receiver) = async_channel::unbounded();
    Ok((run_org(store, orgs, events), receiver))
}

fn start_org(orgs: &Orgs, events: EventSender) -> std::io::Result<Backend> {
    Ok(run_org(open_store(orgs)?, orgs, events))
}

fn open_store(orgs: &Orgs) -> std::io::Result<Arc<Store>> {
    let path = folder()?.path().join(orgs.database_file());
    let new = !path.exists();
    let store = Store::open(&path).map_err(|error| std::io::Error::other(error.to_string()))?;
    if new {
        match orgs.active_guest().map(|org| org.id.as_str()) {
            None => seed(&store),
            Some(NORTHWIND_ORG) => seed_northwind(&store),
            Some(_) => {}
        }
    }
    // The app's settings stay in the home org's cache, as in the live backend.
    if orgs.active_guest().is_some() {
        let home = folder()?.path().join(crate::orgs::HOME_DATABASE);
        let home = Store::open(&home).map_err(|error| std::io::Error::other(error.to_string()))?;
        store.take_app_settings_from(Arc::new(home));
    }
    Ok(Arc::new(store))
}

fn run_org(store: Arc<Store>, orgs: &Orgs, events: EventSender) -> Backend {
    let active = orgs.active_guest().map(|org| org.id.clone());
    // Fabrikam asks for a sign-in the demo never finishes.
    let connection = if active.as_deref() == Some(FABRIKAM_ORG) {
        Connection::SignIn
    } else {
        Connection::Online
    };
    emit(&events, Event::Connection(connection));
    emit(&events, Event::Orgs(org_list()));
    if active.as_deref() != Some(NORTHWIND_ORG) {
        for conversation_id in NORTHWIND_CHATS {
            emit(
                &events,
                Event::OrgMessage {
                    org_id: NORTHWIND_ORG.to_owned(),
                    conversation_id: conversation_id.to_owned(),
                },
            );
        }
    }
    if active.as_deref() != Some(FABRIKAM_ORG) {
        emit(
            &events,
            Event::OrgSignIn {
                org_id: FABRIKAM_ORG.to_owned(),
                needed: true,
            },
        );
    }
    run_home(store, events, active.is_none())
}

/// The commands' task. `home`: the home org (or the personal account), where a colleague writes
/// a little after start.
fn run_home(store: Arc<Store>, events: EventSender, home: bool) -> Backend {
    let tasks = Tasks::default();
    let (commands, receiver) = mpsc::unbounded_channel();
    tasks.spawn(run(store.clone(), receiver, events.clone(), home));
    Backend {
        marks: marks(&store),
        store,
        commands,
        demo: true,
        context: TeamsContext::Work,
        calls: crate::calls::Calls::Demo,
        live: None,
        engine: None,
        personal: None,
        demo_folder: folder().ok(),
        events,
        tasks,
    }
}

/// What is pinned in the release chat and the General channel, and two saved messages.
fn marks(store: &Store) -> super::marks::SharedMarks {
    let find = |conversation_id: &str, words: &str| {
        let messages = store.messages(conversation_id, None, RECEIPT_WINDOW);
        let messages = messages.unwrap_or_default();
        messages
            .into_iter()
            .find(|message| message.body_html.contains(words))
    };
    let general = "19:demo-platform-general@thread.tacv2";
    let mut pins: std::collections::HashMap<String, Vec<teams_core::PinnedMessage>> =
        std::collections::HashMap::new();
    for (conversation_id, words) in [
        (SURPRISE_CHAT, "moved the release"),
        (SURPRISE_CHAT, "Kickoff notes"),
        (general, "new runners"),
    ] {
        if let Some(message) = find(conversation_id, words) {
            let pinned = teams_core::PinnedMessage {
                message_id: message.message_id,
                pinned_at: Some(message.created_at),
                parent_id: None,
            };
            pins.entry(conversation_id.to_owned())
                .or_default()
                .push(pinned);
        }
    }
    let saved = [
        (SURPRISE_CHAT, "git cliff", false),
        (general, "both architectures", true),
    ]
    .into_iter()
    .filter_map(|(conversation_id, words, channel)| {
        let message = find(conversation_id, words)?;
        let text = teams_core::readable_text(&message);
        let at = message.created_at;
        Some(super::marks::entry(&message, channel, text, at))
    })
    .collect();
    super::marks::Marks::demo(saved, pins)
}

/// How long the demo takes to save automatic replies.
const AUTOMATIC_REPLIES_SAVE: Duration = Duration::from_millis(600);

/// The demo mailbox's settings as Graph would hold them (`automaticRepliesSetting` and
/// `timeZone`), off at start. Kept across switches of organization, as they belong to the home
/// mailbox. Read and changed through the same JSON as a real mailbox.
fn mailbox() -> std::sync::MutexGuard<'static, serde_json::Value> {
    static STATE: OnceLock<std::sync::Mutex<serde_json::Value>> = OnceLock::new();
    STATE
        .get_or_init(|| {
            let (start, end) = crate::out_of_office::default_period(Utc::now());
            std::sync::Mutex::new(serde_json::json!({
                "timeZone": "W. Europe Standard Time",
                "automaticRepliesSetting": {
                    "status": "disabled",
                    "externalAudience": "none",
                    "internalReplyMessage": "",
                    "externalReplyMessage": "",
                    "scheduledStartDateTime": crate::out_of_office::graph_time(start, None),
                    "scheduledEndDateTime": crate::out_of_office::graph_time(end, None),
                },
            }))
        })
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The demo's automatic replies as `GET /me/mailboxSettings` would read them.
fn automatic_replies() -> crate::out_of_office::AutomaticReplies {
    let now = Utc::now();
    crate::out_of_office::parse(&mailbox(), now)
        .unwrap_or_else(|| crate::out_of_office::AutomaticReplies::off(now))
}

/// Applies a `PATCH /me/mailboxSettings` body: only the properties it names change.
fn patch_mailbox(body: &serde_json::Value) {
    let mut mailbox = mailbox();
    if let (Some(changes), Some(setting)) = (
        body["automaticRepliesSetting"].as_object(),
        mailbox["automaticRepliesSetting"].as_object_mut(),
    ) {
        for (key, value) in changes {
            setting.insert(key.clone(), value.clone());
        }
    }
}

/// Your status as Teams' presence reports it while automatic replies are in effect
/// (`calendarData.isOutOfOffice` with the reply as its note).
fn with_replies(status: &chatsvc::PresenceStatus) -> chatsvc::PresenceStatus {
    let replies = automatic_replies();
    let on = replies.in_effect(Utc::now());
    chatsvc::PresenceStatus {
        out_of_office: on,
        out_of_office_note: on
            .then(|| replies.internal.clone())
            .filter(|note| !note.is_empty()),
        ..status.clone()
    }
}

/// Waits until `moment`, or for ever without one.
async fn until(moment: Option<DateTime<Utc>>) {
    match moment {
        Some(moment) => {
            let wait = (moment - Utc::now()).to_std().unwrap_or_default();
            tokio::time::sleep(wait).await;
        }
        None => std::future::pending().await,
    }
}

/// `home`: the home org, where a colleague writes a little after start.
async fn run(
    store: Arc<Store>,
    mut commands: mpsc::UnboundedReceiver<Command>,
    events: EventSender,
    home: bool,
) {
    if home {
        let (store, events) = (store.clone(), events.clone());
        tokio::spawn(async move {
            tokio::time::sleep(SURPRISE_DELAY).await;
            let record = message(
                SURPRISE_CHAT,
                ("demo-priya", "Priya Natarajan"),
                Utc::now(),
                "<p>Build 1.4.2 is green on staging 🎉 Can you give the release notes a last look?</p>",
            );
            arrive(&store, &events, record);
        });
    }
    // Demo status: kept here, as Teams keeps it in the account.
    let mut status = chatsvc::PresenceStatus {
        availability: "Available".to_owned(),
        ..chatsvc::PresenceStatus::default()
    };
    emit(&events, Event::OwnStatus(with_replies(&status)));
    // A save runs on its own, so other commands do not wait for it; it says here when it is in.
    let (saved_tx, mut saved) = mpsc::unbounded_channel::<()>();
    let mut teams = super::teams::Demo::new((ME, MY_NAME), &[PRIYA, JONAS, MEI, TOMAS]);
    loop {
        // Teams shows Out of office from the start of the replies' time period to its end.
        let next_change = automatic_replies().next_change(Utc::now());
        let command = tokio::select! {
            command = commands.recv() => match command {
                Some(command) => command,
                None => break,
            },
            () = until(next_change) => {
                emit(&events, Event::OwnStatus(with_replies(&status)));
                continue;
            }
            Some(()) = saved.recv() => {
                emit(&events, Event::OwnStatus(with_replies(&status)));
                continue;
            }
        };
        match command {
            Command::SetAvailability(forced) => {
                status = crate::status::with_forced(&status, forced);
                if forced.is_none() {
                    status.availability = "Available".to_owned();
                }
                emit(&events, Event::OwnStatus(with_replies(&status)));
            }
            Command::SetStatusNote(note) => {
                status = crate::status::with_note(&status, note);
                emit(&events, Event::OwnStatus(with_replies(&status)));
            }
            Command::LoadAutomaticReplies { done } => {
                let _ = done.try_send(Ok(automatic_replies()));
            }
            Command::SetAutomaticReplies { replies, done } => {
                let saved_tx = saved_tx.clone();
                tokio::spawn(async move {
                    let _turn = super::out_of_office::SAVES.lock().await;
                    // As long as a save takes, so the spinner shows.
                    tokio::time::sleep(AUTOMATIC_REPLIES_SAVE).await;
                    patch_mailbox(&crate::out_of_office::body(&replies));
                    let _ = done.try_send(Ok(()));
                    let _ = saved_tx.send(());
                });
            }
            Command::WatchPresence(user_ids) => {
                if user_ids.iter().any(|id| id == JONAS.0) {
                    let events = events.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(PRESENCE_CHANGE).await;
                        JONAS_IN_CALL.store(true, Ordering::Relaxed);
                        emit(&events, Event::PresenceChanged);
                    });
                }
            }
            Command::Send {
                conversation_id,
                body,
                thread_root_id,
                quote_ids,
                share_in_main,
                files,
            } => {
                let mut html = if body.is_empty() {
                    String::new()
                } else {
                    body.shown_html()
                };
                let quotes: String = quote_ids
                    .iter()
                    .filter_map(|id| find(&store, &conversation_id, id))
                    .map(|quoted| teams_core::quote_html(&quote_of(&quoted)))
                    .collect();
                html.insert_str(0, &quotes);
                let mut record = message(&conversation_id, (ME, MY_NAME), Utc::now(), &html);
                record.shared_in_main = share_in_main && thread_root_id.is_some();
                record.reply_to_id = thread_root_id;
                let record = attach(record, &files);
                let (store, events) = (store.clone(), events.clone());
                tokio::spawn(async move {
                    upload(&events, &conversation_id, &files).await;
                    store_own(&store, &events, record);
                    if conversation_id != ECHO_CHAT {
                        return;
                    }
                    // Echo Bot "types" first, so the indicator can be seen.
                    emit(
                        &events,
                        Event::Typing {
                            conversation_id: ECHO_CHAT.to_owned(),
                            user_id: ECHO_BOT.to_owned(),
                            name: "Echo Bot".to_owned(),
                            active: true,
                        },
                    );
                    tokio::time::sleep(ECHO_DELAY).await;
                    let reply = format!(
                        "<p>You said: {}</p>",
                        teams_core::escape_html(body.plain_text().trim())
                    );
                    let record = message(ECHO_CHAT, (ECHO_BOT, "Echo Bot"), Utc::now(), &reply);
                    arrive(&store, &events, record);
                });
            }
            Command::Post {
                channel_id,
                body,
                files,
            } => {
                let record = message(&channel_id, (ME, MY_NAME), Utc::now(), &body.shown_html());
                let record = attach(record, &files);
                let (store, events) = (store.clone(), events.clone());
                tokio::spawn(async move {
                    upload(&events, &channel_id, &files).await;
                    store_own(&store, &events, record);
                });
            }
            Command::MarkActivityRead(id) => {
                change_activity(&store, &events, |snapshot| {
                    snapshot.mark_read(&id);
                });
            }
            Command::MarkAllActivityRead => {
                let now = Utc::now().timestamp_millis();
                change_activity(&store, &events, |snapshot| {
                    snapshot.mark_all_read(now);
                });
            }
            Command::MarkAllRead {
                chat_ids,
                channels,
                done,
            } => {
                let now = Utc::now();
                for id in &chat_ids {
                    let _ = store.mark_chat_read(id, now);
                }
                if channels {
                    let _ = store.mark_all_channels_read();
                }
                emit(&events, Event::SidebarChanged);
                let _ = done.try_send(());
            }
            Command::MarkRead(id) => {
                let result = if store.channel(&id).ok().flatten().is_some() {
                    store.mark_channel_read(&id)
                } else {
                    store.mark_chat_read(&id, Utc::now())
                };
                if result.is_ok() {
                    emit(&events, Event::SidebarChanged);
                }
            }
            // Refused where the real chat path refuses it (`remote.rs`), so the demo shows it.
            Command::React {
                conversation_id,
                reaction,
                ..
            } if !chat_takes_reaction(&reaction)
                && store.chat(&conversation_id).ok().flatten().is_some() =>
            {
                emit(&events, Event::Failed(reaction_failed()));
            }
            Command::React {
                conversation_id,
                message_id,
                reaction,
                on,
            } => change(&store, &events, &conversation_id, &message_id, |record| {
                let mut list = teams_core::reactions(record);
                list.retain(|info| {
                    !(info.reaction_type == reaction && info.user_id.as_deref() == Some(ME))
                });
                if on {
                    list.push(teams_core::ReactionInfo {
                        reaction_type: reaction.clone(),
                        user_id: Some(ME.to_owned()),
                        user_name: Some(MY_NAME.to_owned()),
                        created_at: Some(Utc::now()),
                    });
                }
                record.reactions_json = serde_json::to_string(&list).unwrap_or_default();
            }),
            Command::Edit {
                conversation_id,
                message_id,
                body,
            } => change(&store, &events, &conversation_id, &message_id, |record| {
                // The quote, pictures and files stay, as on Teams (Rusty Teams #748).
                let preserved = teams_core::edit_preserved(record);
                record.body_html = preserved.wrap_body_html(&body.shown_html());
                record.edited_at = Some(Utc::now());
            }),
            Command::Delete {
                conversation_id,
                message_id,
                undo,
            } => change(&store, &events, &conversation_id, &message_id, |record| {
                record.deleted = !undo;
            }),
            Command::NewChat {
                people,
                topic,
                body,
            } => {
                let others: Vec<(&str, &str)> = people
                    .iter()
                    .filter_map(|id| DIRECTORY.iter().find(|(known, _, _)| known == id))
                    .map(|(id, name, _)| (*id, *name))
                    .collect();
                let number = NEXT_ID.fetch_add(1, Ordering::Relaxed);
                let id = format!("demo-chat-new-{number}");
                let (kind, title) = match others.as_slice() {
                    [(_, name)] => ("oneOnOne", (*name).to_owned()),
                    _ => ("group", topic.unwrap_or_default()),
                };
                let mut record = chat(&id, kind, &title, &others, false, false);
                record.last_message_at = Some(Utc::now());
                let _ = store.upsert_chats(&[record]);
                emit(&events, Event::SidebarChanged);
                emit(&events, Event::ChatCreated(id.clone()));
                let first = message(&id, (ME, MY_NAME), Utc::now(), &body.shown_html());
                store_own(&store, &events, first);
            }
            Command::SendVoice {
                conversation_id,
                clip,
                done,
            } => {
                let sent = message(&conversation_id, (ME, MY_NAME), Utc::now(), "");
                let post = teams_core::VoicePost::new(
                    &teams_core::voice_card_id(),
                    VOICE_URL,
                    clip.seconds,
                );
                let record = post
                    .message(&sent.message_id, (ME, MY_NAME))
                    .and_then(|message| teams_core::message_record(&conversation_id, &message));
                if let Some(record) = record {
                    store_own(&store, &events, record);
                }
                let _ = done.try_send(Ok(()));
            }
            // As the chat service does: one new message of yours in the target, the originals
            // oldest first, the comment as teams-core makes it from Markdown.
            Command::Forward {
                source_conversation_id,
                target_conversation_id,
                message_ids,
                comment,
                done,
            } => {
                // In the order given, oldest first, as the chat service keeps it: demo times
                // before their hour today are all two minutes ago and would tie.
                let mut found = store
                    .messages_by_id(&source_conversation_id, &message_ids)
                    .unwrap_or_default();
                let originals: Vec<MessageRecord> = message_ids
                    .iter()
                    .filter_map(|id| found.remove(id))
                    .collect();
                let outcome = if originals.is_empty() {
                    Err(gettext("the message is gone"))
                } else {
                    let comment_html = if comment.trim().is_empty() {
                        String::new()
                    } else {
                        teams_core::markdown_to_html(&comment)
                    };
                    let record = forwarded(
                        &target_conversation_id,
                        ME_PAIR,
                        Utc::now(),
                        &comment_html,
                        &originals,
                    );
                    store_own(&store, &events, record);
                    Ok(())
                };
                let _ = done.try_send(outcome);
            }
            Command::SetReadReceipts { on, saved } => {
                let mut document = teams_core::stored_chat_settings(&store);
                document.apply(teams_core::ChatSettingChange::ReadReceipts(on));
                let done = teams_core::store_chat_settings(&store, &document).is_ok();
                if done {
                    emit(&events, Event::ReceiptsChanged(None));
                }
                let _ = saved.try_send(done);
            }
            Command::MayChangePicture(reply) => {
                let _ = reply.try_send(Ok(true));
            }
            Command::ChangeOwnPicture { picture, reply } => {
                let done = store.upsert_avatar(&store::AvatarRecord {
                    user_id: ME.to_owned(),
                    bytes: picture.map(|picture| picture.jpeg),
                    content_type: "image/jpeg".to_owned(),
                    fetched_at: Utc::now(),
                });
                emit(&events, Event::AvatarsChanged);
                let _ = reply.try_send(done.map_err(|error| error.to_string()));
            }
            Command::ChangeChat {
                chat_id,
                change,
                reply,
            } => {
                let done = super::chats::demo(&store, (ME, MY_NAME), &chat_id, change);
                emit(&events, Event::MessagesChanged(chat_id));
                emit(&events, Event::SidebarChanged);
                let _ = reply.try_send(done.map_err(|error| error.to_string()));
            }
            Command::PinChat {
                chat_id,
                pinned,
                done,
            } => match super::pins::demo(&store, &chat_id, pinned) {
                Ok(()) => {
                    emit(&events, Event::SidebarChanged);
                    let _ = done.try_send(());
                }
                Err(error) => {
                    log::warn!("demo chat not pinned: {error}");
                    emit(&events, Event::Failed(super::pin_failed(pinned)));
                }
            },
            Command::ListChat {
                chat_id,
                change,
                done,
            } => match super::chat_list::demo(&store, &chat_id, &change) {
                Ok(()) => {
                    emit(&events, Event::SidebarChanged);
                    let _ = done.try_send(());
                }
                Err(error) => {
                    log::warn!("demo chat list not changed: {error}");
                    emit(&events, Event::Failed(change.failed()));
                }
            },
            Command::Team { request, reply } => {
                let redraws = request.redraws();
                let (answer, changed) = teams.answer(&store, request);
                if changed {
                    emit(&events, Event::SidebarChanged);
                }
                if let Some(id) = redraws {
                    emit(&events, Event::MessagesChanged(id));
                }
                let _ = reply.try_send(answer);
            }
            Command::FollowThread {
                channel_id,
                root_id,
                follow,
                done,
            } => {
                let state = if follow {
                    teams_core::PostFollowState::ExplicitFollow
                } else {
                    teams_core::PostFollowState::ExplicitUnfollow
                };
                let followed = store.set_thread_follow(&channel_id, &root_id, state.code());
                let _ = done.try_send(followed.map(|_| ()).map_err(|error| error.to_string()));
            }
            Command::Open(_)
            | Command::OpenThread { .. }
            | Command::LoadOlder { .. }
            | Command::LoadOlderChats { .. }
            | Command::FetchAvatars(_)
            | Command::Typing { .. }
            | Command::ShowSignIn
            | Command::TryAgain => {}
        }
    }
}

/// The demo's people directory for New chat: (user id, name, email).
/// What an "@" may name in the demo, after teams-core's `mention_candidates` and Rusty Teams'
/// demo: a chat's members and Everyone in a group chat, and once something is typed the
/// directory's people who are not in the chat; in a channel the directory's people, the channel,
/// its team and a "Designers" tag.
pub fn mention_candidates(
    store: &Store,
    conversation_id: &str,
    query: &str,
) -> Vec<teams_core::MentionCandidate> {
    use teams_core::{MentionCandidate, PersonCandidate, PersonSource};
    let needle = query.trim().to_lowercase();
    let matches = |name: &str| {
        let name = name.to_lowercase();
        name.starts_with(&needle)
            || name
                .split_whitespace()
                .any(|word| word.starts_with(&needle))
    };
    let person = |user_id: &str, name: &str, source: PersonSource| {
        MentionCandidate::Person(PersonCandidate {
            user_id: user_id.to_owned(),
            display_name: name.to_owned(),
            mail: DIRECTORY
                .iter()
                .find(|(id, ..)| *id == user_id)
                .map(|(.., mail)| (*mail).to_owned()),
            job_title: None,
            source,
        })
    };
    let mut found = Vec::new();
    if let Ok(Some(channel)) = store.channel(conversation_id) {
        let team = store.team(&channel.team_id).ok().flatten();
        found.push(MentionCandidate::Channel {
            channel_id: channel.id.clone(),
            name: channel.name.clone(),
        });
        if let Some(team) = team {
            found.push(MentionCandidate::Team {
                team_id: team.id.clone(),
                name: team.name.clone(),
            });
        }
        found.push(MentionCandidate::Tag {
            tag_id: "demo-tag-designers".to_owned(),
            name: "Designers".to_owned(),
            member_count: Some(3),
        });
        // As teams-core: the channel's own entries come before people from the directory.
        found.extend(
            DIRECTORY
                .iter()
                .filter(|(id, ..)| *id != ME)
                .map(|(id, name, _)| person(id, name, PersonSource::Directory)),
        );
        found.retain(|candidate| matches(candidate.display_name()));
        return found;
    }
    let Ok(Some(chat)) = store.chat(conversation_id) else {
        return found;
    };
    if !chat.kind.eq_ignore_ascii_case("oneOnOne") {
        found.push(MentionCandidate::Everyone {
            chat_id: conversation_id.to_owned(),
        });
    }
    found.extend(chat.members.iter().filter_map(|member| {
        let user_id = member.user_id.as_deref()?;
        (user_id != ME && !member.is_bot())
            .then(|| person(user_id, &member.display_name, PersonSource::Member))
    }));
    if !needle.is_empty() {
        let in_chat = |id: &str| {
            let mut members = chat.members.iter();
            id == ME || members.any(|member| member.user_id.as_deref() == Some(id))
        };
        found.extend(
            DIRECTORY
                .iter()
                .filter(|(id, ..)| !in_chat(id))
                .map(|(id, name, _)| person(id, name, PersonSource::NotInChat)),
        );
    }
    found.retain(|candidate| matches(candidate.display_name()));
    found
}

pub const DIRECTORY: [(&str, &str, &str); 6] = [
    ("demo-priya", "Priya Natarajan", "priya@demo.example"),
    ("demo-jonas", "Jonas Weber", "jonas@demo.example"),
    ("demo-mei", "Mei Lin", "mei@demo.example"),
    ("demo-tomas", "Tomás Ortega", "tomas@demo.example"),
    ("demo-ana", "Ana Costa", "ana@demo.example"),
    ("demo-lukas", "Lukas Brandt", "lukas@demo.example"),
];

/// The demo uploads nothing: the message carries the files' names and sizes.
fn attach(mut record: MessageRecord, files: &[Attachment]) -> MessageRecord {
    if files.is_empty() {
        return record;
    }
    show_pictures(&mut record, files);
    let shared: Vec<(String, u64)> = files
        .iter()
        .filter(|file| matches!(file, Attachment::File(_)))
        .map(|file| (file.name(), file.size().unwrap_or(0)))
        .collect();
    if shared.is_empty() {
        return record;
    }
    let named: Vec<(&str, u64)> = shared
        .iter()
        .map(|(name, size)| (name.as_str(), *size))
        .collect();
    with_files(record, &named)
}

/// Pasted pictures below the text, kept where the demo's pictures are.
fn show_pictures(record: &mut MessageRecord, files: &[Attachment]) {
    use gtk::prelude::TextureExt;
    for file in files {
        match file {
            Attachment::Gif(gif) => record.body_html.push_str(&crate::gifs::html(gif)),
            Attachment::Sticker(sticker) => {
                record
                    .body_html
                    .push_str(&crate::gifs::sticker_html(sticker));
            }
            Attachment::File(_) | Attachment::Picture(_) => {}
        }
    }
    let pictures = files.iter().filter_map(|file| match file {
        Attachment::Picture(picture) => Some(picture),
        Attachment::File(_) | Attachment::Gif(_) | Attachment::Sticker(_) => None,
    });
    for (index, picture) in pictures.enumerate() {
        let (width, height) = (picture.texture.width(), picture.texture.height());
        record.body_html.push_str(&format!(
            "<p><img src=\"https://example.com/images/{}-{index}.png\" width=\"{width}\" \
             height=\"{height}\" alt=\"image\"></p>",
            record.message_id
        ));
        let image = teams_core::images(record).pop();
        if let Some(path) = image.and_then(|image| crate::files::demo_picture_path(&image.id)) {
            let _ = std::fs::write(path, picture.bytes.as_slice());
        }
    }
}

fn find(store: &Store, conversation_id: &str, message_id: &str) -> Option<MessageRecord> {
    store
        .messages_by_id(conversation_id, &[message_id.to_owned()])
        .ok()?
        .remove(message_id)
}

fn quote_of(record: &MessageRecord) -> teams_core::QuoteInfo {
    teams_core::QuoteInfo {
        message_id: record.message_id.clone(),
        preview: teams_core::readable_text(record),
        sender_name: record.sender_name.clone(),
    }
}

/// Changes a stored message (reaction, edit, delete) and redraws it.
fn change(
    store: &Store,
    events: &EventSender,
    conversation_id: &str,
    message_id: &str,
    update: impl FnOnce(&mut MessageRecord),
) {
    let Some(mut record) = find(store, conversation_id, message_id) else {
        return;
    };
    update(&mut record);
    let _ = store.upsert_messages(std::slice::from_ref(&record));
    emit(events, Event::MessagesChanged(conversation_id.to_owned()));
    emit(events, Event::SidebarChanged);
}

/// Files take a moment to upload in the demo too, so the progress can be seen.
async fn upload(events: &EventSender, conversation_id: &str, files: &[Attachment]) {
    for file in files {
        if !matches!(file, Attachment::File(_)) {
            continue;
        }
        let file = file.name();
        for percent in (0..=100).step_by(5) {
            emit(
                events,
                Event::UploadProgress {
                    conversation_id: conversation_id.to_owned(),
                    file: file.clone(),
                    percent,
                },
            );
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    }
}

fn store_own(store: &Store, events: &EventSender, record: MessageRecord) {
    let id = record.conversation_id.clone();
    let _ = store.upsert_messages(std::slice::from_ref(&record));
    touch(store, &record);
    emit(events, Event::MessagesChanged(id));
    emit(events, Event::SidebarChanged);
}

/// A message from someone else: stored, the chat turns unread, and the UI may notify.
fn arrive(store: &Store, events: &EventSender, record: MessageRecord) {
    let id = record.conversation_id.clone();
    let _ = store.upsert_messages(std::slice::from_ref(&record));
    touch(store, &record);
    if let Ok(Some(chat)) = store.chat(&id) {
        let read = chat
            .last_read_at
            .unwrap_or(record.created_at - Span::seconds(1));
        let _ = store.mark_chat_unread(&id, read);
    }
    emit(events, Event::MessagesChanged(id));
    emit(events, Event::SidebarChanged);
    if let Some(incoming) = incoming_for(store, &record, Some(ME), &[]) {
        emit(events, Event::Incoming(incoming));
    }
}

fn touch(store: &Store, record: &MessageRecord) {
    let id = &record.conversation_id;
    if let Ok(Some(mut channel)) = store.channel(id) {
        channel.last_message_at = Some(record.created_at);
        let _ = store.upsert_channels(&[channel]);
        return;
    }
    let mut preview = crate::format::one_line(&teams_core::readable_text(record));
    // A forward without a comment, in teams-core's chat list words.
    if preview.is_empty() && teams_core::is_forwarded(record) {
        teams_core::FORWARD_PREVIEW.clone_into(&mut preview);
    }
    // A voice message, in teams-core's words too.
    if preview.is_empty()
        && let Some(text) =
            teams_core::message_preview(&record.body_html, &teams_core::attachments(record))
    {
        preview = text;
    }
    let _ = store.update_chat_preview(
        id,
        record.created_at,
        &ChatPreview {
            text: Some(&preview),
            sender_id: record.sender_id.as_deref(),
            sender_name: record.sender_name.as_deref(),
            deleted: false,
        },
        false,
    );
}

fn at(days_ago: i64, hour: u32, minute: u32) -> DateTime<Utc> {
    let day = Local::now().date_naive() - Span::days(days_ago);
    let local = day.and_hms_opt(hour, minute, 0).expect("valid time");
    Local
        .from_local_datetime(&local)
        .earliest()
        .map_or_else(Utc::now, |time| time.with_timezone(&Utc))
        .min(Utc::now() - Span::minutes(2))
}

fn message(
    conversation_id: &str,
    (sender_id, sender_name): (&str, &str),
    created_at: DateTime<Utc>,
    body_html: &str,
) -> MessageRecord {
    let number = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    MessageRecord {
        conversation_id: conversation_id.to_owned(),
        message_id: format!("{}{number:04}", created_at.timestamp_millis()),
        sender_id: Some(sender_id.to_owned()),
        sender_name: Some(sender_name.to_owned()),
        created_at,
        body_html: body_html.to_owned(),
        attachments_json: "[]".to_owned(),
        reactions_json: "[]".to_owned(),
        mentions_json: "[]".to_owned(),
        links_json: "[]".to_owned(),
        ..MessageRecord::default()
    }
}

/// The Weekly sync's "Recording is ready" lines, as Teams posts them when a recording is saved:
/// one per meeting its Recap lists (`crate::recap::demo`), under the same message ids.
fn recording_lines(now: DateTime<Utc>) -> Vec<MessageRecord> {
    let chat = crate::recap::demo::RECAP_CHAT;
    crate::recap::demo::occurrences(chat, now)
        .into_iter()
        .enumerate()
        .map(|(index, occurrence)| {
            let length = occurrence.duration_seconds.unwrap_or_default();
            let event = teams_core::CallEvent {
                phase: teams_core::CallPhase::RecordingSaved,
                call_type: teams_core::CallType::Meeting,
                call_id: format!("demo-sync-{index}"),
                duration_seconds: occurrence.duration_seconds,
                initiator_id: None,
                initiator_name: None,
                participant_ids: Vec::new(),
                participant_names: Vec::new(),
                recording: Some(teams_core::Recording {
                    name: occurrence.recording_name,
                    url: Some(occurrence.recording_url),
                    organizer_id: occurrence.organizer_id,
                }),
                huddle: false,
            };
            MessageRecord {
                conversation_id: chat.to_owned(),
                message_id: occurrence.message_id,
                created_at: occurrence.started_at.unwrap_or(now) + Span::seconds(length as i64),
                attachments_json: "[]".to_owned(),
                reactions_json: "[]".to_owned(),
                mentions_json: "[]".to_owned(),
                links_json: "[]".to_owned(),
                call_event_json: Some(event.to_json()),
                ..MessageRecord::default()
            }
        })
        .collect()
}

/// A forward as Graph serves it and teams-core reads it (`forwards`): the comment, an
/// `<attachment>` marker for each original and the originals in `forwardedMessageReference`
/// attachments. Rusty Teams' demo `forwarded_message` makes one quote per original, too.
fn forwarded(
    conversation_id: &str,
    sender: (&str, &str),
    created_at: DateTime<Utc>,
    comment_html: &str,
    originals: &[MessageRecord],
) -> MessageRecord {
    let mut record = message(conversation_id, sender, created_at, comment_html);
    let mut attachments = Vec::new();
    for original in originals {
        let id = &original.message_id;
        record
            .body_html
            .push_str(&format!("<attachment id=\"{id}\"></attachment>"));
        let content = serde_json::json!({
            "originalMessageId": id,
            "originalMessageContent": original.body_html,
            "originalConversationId": original.conversation_id,
            "originalSentDateTime": original.created_at.to_rfc3339(),
            "originalMessageSender": {
                "user": { "id": original.sender_id, "displayName": original.sender_name },
            },
        });
        attachments.push(serde_json::json!({
            "content_type": teams_core::FORWARDED_CONTENT_TYPE,
            "id": id,
            "content": content.to_string(),
        }));
    }
    record.attachments_json = serde_json::Value::Array(attachments).to_string();
    record
}

/// Files shared with the message: (name, size in bytes).
fn with_files(mut record: MessageRecord, files: &[(&str, u64)]) -> MessageRecord {
    let list: Vec<_> = files
        .iter()
        .map(|(name, size)| {
            serde_json::json!({
                "content_type": "reference",
                "name": name,
                "url": format!("https://example.com/files/{name}"),
                "text": null,
                "size": size,
            })
        })
        .collect();
    record.attachments_json = serde_json::Value::Array(list).to_string();
    record
}

fn reactions(mut record: MessageRecord, reactions: &[(&str, &str)]) -> MessageRecord {
    let list: Vec<_> = reactions
        .iter()
        .map(|(kind, user)| {
            serde_json::json!({ "reaction_type": kind, "user_id": user, "user_name": null })
        })
        .collect();
    record.reactions_json = serde_json::Value::Array(list).to_string();
    record
}

fn member(id: &str, name: &str) -> MemberRecord {
    MemberRecord {
        user_id: Some(id.to_owned()),
        display_name: name.to_owned(),
    }
}

fn chat(
    id: &str,
    kind: &str,
    title: &str,
    others: &[(&str, &str)],
    unread: bool,
    muted: bool,
) -> ChatRecord {
    let mut members = vec![member(ME, MY_NAME)];
    members.extend(others.iter().map(|(id, name)| member(id, name)));
    ChatRecord {
        id: id.to_owned(),
        kind: kind.to_owned(),
        title: title.to_owned(),
        member_summary: others
            .iter()
            .map(|(_, name)| *name)
            .collect::<Vec<_>>()
            .join(", "),
        last_message_at: None,
        preview_at: None,
        last_read_at: if unread {
            Some(at(30, 9, 0))
        } else {
            Some(Utc::now())
        },
        unread,
        muted,
        members,
        last_message_preview: None,
        last_message_sender_id: None,
        last_message_sender_name: None,
        last_message_deleted: false,
        last_event_system: false,
        keeps_stored_preview: false,
        without_last_message: false,
        keeps_stored_time: false,
        picture_url: None,
        picture_known: false,
        ..ChatRecord::default()
    }
}

const PRIYA: (&str, &str) = ("demo-priya", "Priya Natarajan");
const JONAS: (&str, &str) = ("demo-jonas", "Jonas Weber");
const MEI: (&str, &str) = ("demo-mei", "Mei Lin");
const TOMAS: (&str, &str) = ("demo-tomas", "Tomás Ortega");
const ME_PAIR: (&str, &str) = (ME, MY_NAME);

/// Where teams-core keeps the feed (its `META_ACTIVITY_FEED`).
const ACTIVITY_META: &str = "activity_feed";

fn change_activity(
    store: &Store,
    events: &async_channel::Sender<Event>,
    change: impl FnOnce(&mut chatsvc::ActivitySnapshot),
) {
    let mut snapshot = teams_core::stored_activity_feed(store).unwrap_or_default();
    change(&mut snapshot);
    if let Ok(text) = serde_json::to_string(&snapshot) {
        let _ = store.set_meta(ACTIVITY_META, &text);
    }
    let _ = events.send_blocking(Event::ActivityChanged);
}

/// A few items pointing at demo messages: a mention, a reaction and a missed call.
fn seed_activity(store: &Store) {
    let find = |conversation: &str, text: &str| {
        store
            .messages(conversation, None, 500)
            .ok()?
            .into_iter()
            .find(|record| record.body_html.contains(text))
    };
    let item = |number: i64,
                (activity_type, subtype): (&str, &str),
                (thread, message): (&str, Option<&store::MessageRecord>),
                (user_id, name): (&str, &str),
                (preview, topic): (&str, Option<&str>),
                minutes_later: i64| {
        let at = message.map_or_else(Utc::now, |record| record.created_at)
            + chrono::Duration::minutes(minutes_later);
        chatsvc::ActivityItem {
            message_id: format!("demo-activity-{number}"),
            activity_id: format!("demo-activity-{number}"),
            activity_type: activity_type.to_owned(),
            activity_subtype: subtype.to_owned(),
            source_thread_id: thread.to_owned(),
            source_message_id: message.map(|record| record.message_id.clone()),
            source_reply_chain_id: None,
            source_user_id: Some(user_id.to_owned()),
            source_user_name: name.to_owned(),
            source_app_name: None,
            preview: preview.to_owned(),
            preview_template: String::new(),
            thread_topic: topic.map(str::to_owned),
            thread_type: None,
            count: 1,
            timestamp_ms: at.timestamp_millis(),
            version_ms: at.timestamp_millis(),
            read_flag: false,
            tap_url: None,
            meeting_thread_id: None,
            template_parameters: Default::default(),
            event_start_ms: None,
            event_end_ms: None,
        }
    };
    let handover = find("19:demo-platform-general@thread.tacv2", "could you own");
    let call_me = find("demo-chat-priya", "Sure, call me");
    let mut missed = item(3, ("call", "missedCall"), ("", None), TOMAS, ("", None), 0);
    missed.timestamp_ms -= 26 * 3600 * 1000;
    missed.read_flag = true;
    let items = vec![
        item(
            1,
            ("mentionInCommunity", "person"),
            ("19:demo-platform-general@thread.tacv2", handover.as_ref()),
            JONAS,
            (
                "Sam Sample could you own the on-call handover doc this week?",
                Some("General"),
            ),
            1,
        ),
        item(
            2,
            ("reactionInChat", "like"),
            ("demo-chat-priya", call_me.as_ref()),
            PRIYA,
            ("Sure, call me when you're ready.", None),
            1,
        ),
        missed,
    ];
    let snapshot = chatsvc::ActivitySnapshot {
        items,
        ..Default::default()
    };
    if let Ok(text) = serde_json::to_string(&snapshot) {
        let _ = store.set_meta(ACTIVITY_META, &text);
    }
}

pub fn seed(store: &Store) {
    seed_chats(store, TeamsContext::Work);
    let _ = super::pins::demo(store, SURPRISE_CHAT, true);
    seed_teams(store);
}

/// The demo as a personal account: its chats, and none of what the personal path lacks.
pub fn seed_personal(store: &Store) {
    seed_chats(store, TeamsContext::Personal);
}

/// What a personal account's demo leaves out: the Echo bot (a calling bot) and the meeting's
/// chat; files and meeting links go from the other chats.
fn personal_chat(id: &str) -> bool {
    id != ECHO_CHAT && id != "demo-chat-sync"
}

fn seed_chats(store: &Store, context: TeamsContext) {
    let personal = context == TeamsContext::Personal;
    let _ = store.set_meta(super::META_USER_ID, ME);
    let _ = store.set_meta(super::META_DISPLAY_NAME, MY_NAME);

    let mut chats = vec![
        chat("demo-chat-priya", "oneOnOne", "", &[PRIYA], true, false),
        chat(
            SURPRISE_CHAT,
            "group",
            "Release planning",
            &[PRIYA, JONAS, MEI],
            false,
            false,
        ),
        chat(
            ECHO_CHAT,
            "oneOnOne",
            "",
            &[(ECHO_BOT, "Echo Bot")],
            false,
            false,
        ),
        chat("demo-chat-jonas", "oneOnOne", "", &[JONAS], false, false),
        chat(
            "demo-chat-sync",
            "meeting",
            "Weekly sync",
            &[JONAS, MEI, TOMAS],
            false,
            false,
        ),
        chat(
            "demo-chat-lunch",
            "group",
            "Lunch crew",
            &[MEI, TOMAS],
            true,
            true,
        ),
    ];
    if personal {
        chats.retain(|chat| personal_chat(&chat.id));
    }
    let _ = store.upsert_chats(&chats);
    // Mute state is not part of the chat upsert.
    for chat in chats.iter().filter(|chat| chat.muted) {
        let _ = store.set_chat_muted(&chat.id, true);
    }

    let mut messages = vec![
        message(
            "demo-chat-priya",
            PRIYA,
            at(0, 9, 12),
            "<p>Morning! Do you have ten minutes before standup?</p>",
        ),
        message(
            "demo-chat-priya",
            ME_PAIR,
            at(0, 9, 14),
            "<p>Sure, call me when you're ready.</p>",
        ),
        message(
            "demo-chat-priya",
            PRIYA,
            at(0, 9, 15),
            "<p>Great, it's about the <b>migration plan</b>. I wrote down the open points:</p><ol><li>Freeze schema changes on Thursday</li><li>Dry run on staging</li><li>Rollback script reviewed by two people</li></ol>",
        ),
        message(
            "demo-chat-priya",
            PRIYA,
            at(0, 9, 16),
            "<p>The draft is here: <a href=\"https://example.com/migration-plan\">migration plan</a></p>",
        ),
        forwarded(
            "demo-chat-priya",
            PRIYA,
            at(0, 9, 18),
            "<p>This is the window of our dry run, FYI.</p>",
            &[MessageRecord {
                // Graph names the original's sender by id only; the list finds the name.
                sender_name: None,
                ..message(
                    "19:demo-platform-general@thread.tacv2",
                    TOMAS,
                    at(1, 9, 0),
                    "<p>Heads-up: the build cluster gets <b>new runners</b> tonight. Expect queued jobs between 22:00 and 23:00.</p>",
                )
            }],
        ),
        with_files(
            message(
                SURPRISE_CHAT,
                JONAS,
                at(9, 11, 20),
                "<p>Kickoff notes are in the <a href=\"https://wiki.example.com/release/1.4\">release wiki</a>, and Tomás's budget is attached.</p>",
            ),
            &[("Release-Budget-Q4.xlsx", 31_744)],
        ),
        reactions(
            message(
                SURPRISE_CHAT,
                JONAS,
                at(1, 16, 40),
                "<p>I moved the release to <b>Wednesday</b> so QA has one more day.</p>",
            ),
            &[("like", "demo-priya"), ("like", ME), ("heart", "demo-mei")],
        ),
        message(
            SURPRISE_CHAT,
            MEI,
            at(1, 16, 45),
            "<p>Works for me. The changelog command is</p><pre><code>git cliff --unreleased --tag v1.4.2</code></pre>",
        ),
        message(
            SURPRISE_CHAT,
            ME_PAIR,
            at(1, 16, 52),
            "<p>Thanks both, I'll update the calendar invite.</p>",
        ),
        with_files(
            message(
                SURPRISE_CHAT,
                MEI,
                at(1, 17, 5),
                "<p>Whiteboard from the planning session, and the checklist:</p><p><img src=\"https://example.com/images/whiteboard.png\" width=\"1280\" height=\"720\" alt=\"Whiteboard\"></p>",
            ),
            &[
                ("Release-Checklist-Q4.xlsx", 48_213),
                ("Rollout-Plan.pdf", 2_306_867),
            ],
        ),
        message(
            SURPRISE_CHAT,
            PRIYA,
            at(0, 8, 30),
            "<p>Reminder: staging deploy starts at 11:00.</p>",
        ),
        message(
            ECHO_CHAT,
            (ECHO_BOT, "Echo Bot"),
            at(2, 10, 0),
            "<p>Hi! Send me anything and I'll repeat it. Try <b>bold</b>, <i>italics</i> or a list.</p>",
        ),
        with_files(
            message(
                "demo-chat-jonas",
                JONAS,
                at(3, 14, 5),
                "<p>Here are the slides from yesterday.</p>",
            ),
            &[
                ("Q4-Review.pptx", 3_250_000),
                ("Roadmap-sketch.png", 840_000),
            ],
        ),
        message(
            "demo-chat-jonas",
            ME_PAIR,
            at(3, 14, 20),
            "<p>Thank you! 🙏</p>",
        ),
        message(
            "demo-chat-jonas",
            JONAS,
            at(1, 16, 45),
            "<p>Customer review tomorrow at 10: <a href=\"https://teams.microsoft.com/meet/312456789012?p=Ab12Cd\">Join the meeting</a></p>",
        ),
        message(
            "demo-chat-sync",
            TOMAS,
            at(5, 10, 31),
            "<p>Notes are in the meeting tab.</p>",
        ),
        with_files(
            message(
                "demo-chat-sync",
                MEI,
                at(5, 10, 40),
                &format!(
                    "<p>This is how the new start page moves:</p><p><video src=\"{}\" \
                     width=\"640\" height=\"360\" itemtype=\"http://schema.skype.com/AMSVideo\"></video></p>",
                    crate::demo_video::CLIP
                ),
            ),
            &[("Start-page.webm", 250_000)],
        ),
        message(
            "demo-chat-lunch",
            TOMAS,
            at(0, 11, 50),
            "<p>Pizza or ramen today? 🍕🍜</p>",
        ),
        message("demo-chat-lunch", MEI, at(0, 11, 52), "<p>Ramen!</p>"),
    ];
    if personal {
        // Meetings too: their join links would only open the browser.
        messages.retain(|record| {
            personal_chat(&record.conversation_id) && !record.body_html.contains("/meet/")
        });
        // Files go; a forward keeps its original.
        for record in messages
            .iter_mut()
            .filter(|record| !teams_core::is_forwarded(record))
        {
            record.attachments_json = "[]".to_owned();
        }
    } else {
        // Before the chats' last messages, which stay their previews.
        let recordings = recording_lines(Utc::now());
        let _ = store.upsert_messages(&recordings);
        for record in &recordings {
            touch(store, record);
        }
    }
    let _ = store.upsert_messages(&messages);
    for record in &messages {
        touch(store, record);
    }
}

/// Reviews is laid out as threads and Release planning has one: a question with its answers.
fn seed_threads(store: &Store) {
    let layout = |id: &str, threaded: bool| store::ChannelLayoutRecord {
        channel_id: id.to_owned(),
        general: id.ends_with("general") || id.ends_with("general@thread.tacv2"),
        hidden: false,
        tabs: Vec::new(),
        notifications: store::ChannelNotifications::default(),
        substrate_group_id: None,
        threaded,
        external_members: false,
        access: store::ChannelAccess::default(),
    };
    let team = |id: &str, owner: bool, channels: Vec<store::ChannelLayoutRecord>| {
        store::TeamLayoutRecord {
            team_id: id.to_owned(),
            copy_blocked: false,
            hidden: false,
            rights: store::TeamRights {
                owner,
                add_channel: true,
                add_private_channel: true,
                edit_channel: owner,
                delete_channel: owner,
                leave: true,
                add_workflow: false,
            },
            channels,
        }
    };
    let _ = store.replace_team_layout(&[
        team(
            "demo-team-design",
            true,
            vec![
                layout("demo-ch-design-general", false),
                layout(THREADS_CHANNEL, true),
            ],
        ),
        team(
            "demo-team-platform",
            false,
            vec![
                layout("19:demo-platform-general@thread.tacv2", false),
                layout("demo-ch-platform-deploy", false),
                layout("demo-ch-platform-incidents", false),
            ],
        ),
    ]);
    if let Ok(Some(mut chat)) = store.chat(SURPRISE_CHAT) {
        chat.threaded = Some(true);
        let _ = store.upsert_chats(&[chat]);
    }
    let mut messages = Vec::new();
    for (conversation, days, question, answers) in [
        (
            THREADS_CHANNEL,
            4,
            "<p>New icons for the sidebar: outline or filled?</p>",
            [
                (MEI, "<p>Outline reads better at 16 px.</p>"),
                (JONAS, "<p>Agreed, filled only for the selected tab.</p>"),
            ],
        ),
        (
            SURPRISE_CHAT,
            0,
            "<p>Who writes the release notes this time?</p>",
            [
                (JONAS, "<p>I can take the first half.</p>"),
                (PRIYA, "<p>Then I do the second.</p>"),
            ],
        ),
    ] {
        let root = message(conversation, TOMAS, at(days, 8, 10), question);
        for (index, (sender, text)) in answers.into_iter().enumerate() {
            let mut answer = message(conversation, sender, at(days, 8, 12 + index as u32), text);
            answer.reply_to_id = Some(root.message_id.clone());
            messages.push(answer);
        }
        messages.push(root);
    }
    messages.push(message(
        THREADS_CHANNEL,
        MEI,
        at(4, 9, 0),
        "<p>The contrast check of the dark theme is done.</p>",
    ));
    let _ = store.upsert_messages(&messages);
}

fn seed_teams(store: &Store) {
    let teams = vec![
        TeamRecord {
            id: "demo-team-platform".into(),
            name: "Platform Team".into(),
        },
        TeamRecord {
            id: "demo-team-design".into(),
            name: "Design Guild".into(),
        },
    ];
    let _ = store.upsert_teams(&teams);
    let channel = |id: &str, team: &str, name: &str, unread: bool, days: i64| ChannelRecord {
        id: id.into(),
        team_id: team.into(),
        name: name.into(),
        membership_type: Some("standard".into()),
        last_message_at: Some(at(days, 12, 0)),
        unread,
    };
    let _ = store.upsert_channels(&[
        channel(
            "19:demo-platform-general@thread.tacv2",
            "demo-team-platform",
            "General",
            true,
            0,
        ),
        channel(
            "demo-ch-platform-deploy",
            "demo-team-platform",
            "Deployments",
            false,
            1,
        ),
        channel(
            "demo-ch-platform-incidents",
            "demo-team-platform",
            "Incidents",
            false,
            9,
        ),
        channel(
            "demo-ch-design-general",
            "demo-team-design",
            "General",
            false,
            2,
        ),
        channel(
            "demo-ch-design-reviews",
            "demo-team-design",
            "Reviews",
            false,
            4,
        ),
    ]);

    seed_threads(store);

    let general = "19:demo-platform-general@thread.tacv2";
    let post = message(
        general,
        TOMAS,
        at(1, 9, 0),
        "<p>Heads-up: the build cluster gets new runners tonight. Expect queued jobs between 22:00 and 23:00.</p>",
    );
    let mut reply = message(
        general,
        MEI,
        at(1, 9, 20),
        "<p>Will the ARM runners be part of it?</p>",
    );
    reply.reply_to_id = Some(post.message_id.clone());
    let mut answer = message(
        general,
        TOMAS,
        at(1, 9, 25),
        "<p>Yes, both architectures.</p>",
    );
    answer.reply_to_id = Some(post.message_id.clone());
    let mut second = message(
        general,
        JONAS,
        at(0, 10, 3),
        "<p><at id=\"0\">Sam Sample</at> could you own the on-call handover doc this week?</p>",
    );
    second.mentions_json =
        serde_json::json!([{ "user_id": ME, "name": MY_NAME, "id": 0 }]).to_string();
    second.importance = MessageImportance::High;
    second.subject = Some("On-call handover".into());
    let deploy = message(
        "demo-ch-platform-deploy",
        PRIYA,
        at(1, 15, 0),
        "<p>Staging is on 1.4.2-rc1.</p>",
    );
    let design = message(
        "demo-ch-design-general",
        MEI,
        at(2, 13, 0),
        "<p>New icon set is up for review 🎨</p>",
    );
    // A channel meeting: its post carries the join link naming the post, and the meeting's
    // chat is the post's replies.
    let mut meeting = message(general, JONAS, at(0, 9, 30), "");
    meeting.message_id = crate::calls::demo::CHANNEL_MEETING_POST.to_owned();
    meeting.subject = Some("Sprint review".into());
    meeting.body_html = format!(
        "<p>Sprint review is on now. <a href=\"https://teams.microsoft.com/l/meetup-join/19%3ademo-platform-general%40thread.tacv2/{}?context=%7b%22Tid%22%3a%22demo-tenant%22%2c%22Oid%22%3a%22demo-jonas%22%7d\">Join the meeting</a></p>",
        meeting.message_id
    );
    let mut notes = message(
        general,
        MEI,
        at(0, 9, 32),
        "<p>Demo notes are in the Files tab.</p>",
    );
    notes.reply_to_id = Some(meeting.message_id.clone());
    let mut late = message(
        general,
        PRIYA,
        at(0, 9, 34),
        "<p>Two minutes late, sorry!</p>",
    );
    late.reply_to_id = Some(meeting.message_id.clone());
    // A Teams link to Tomas' answer, which opens it in the channel.
    let link = teams_core::channel_message_link(&teams_core::ChannelLinkInput {
        tenant_id: "demo-tenant".into(),
        group_id: "demo-team-platform".into(),
        channel_id: general.into(),
        team_name: "Platform Team".into(),
        channel_name: "General".into(),
        root_id: post.message_id.clone(),
        message_id: answer.message_id.clone(),
        created_ms: answer.created_at.timestamp_millis(),
    });
    let pointer = message(
        "demo-chat-lunch",
        MEI,
        at(1, 9, 40),
        &format!(
            "<p>Tomás answered the runner question: <a href=\"{}\">Build runners in General</a></p>",
            link.replace('&', "&amp;")
        ),
    );
    let _ = store.upsert_messages(&[
        post, reply, answer, meeting, notes, late, second, deploy, design, pointer,
    ]);
    seed_activity(store);
}

const OLIVIA: (&str, &str) = ("demo-nw-olivia", "Olivia Brandt");
const RAFAEL: (&str, &str) = ("demo-nw-rafael", "Rafael Costa");

/// Northwind Traders, where the account is a guest: two chats with news and one team.
fn seed_northwind(store: &Store) {
    let _ = store.set_meta(super::META_USER_ID, ME);
    let _ = store.set_meta(super::META_DISPLAY_NAME, MY_NAME);
    let [olivia_chat, suppliers] = NORTHWIND_CHATS;
    let _ = store.upsert_chats(&[
        chat(olivia_chat, "oneOnOne", "", &[OLIVIA], true, false),
        chat(
            suppliers,
            "group",
            "Supplier review",
            &[OLIVIA, RAFAEL],
            true,
            false,
        ),
    ]);
    let general = "19:demo-nw-general@thread.tacv2";
    let _ = store.upsert_teams(&[TeamRecord {
        id: "demo-nw-team".into(),
        name: "Northwind Partners".into(),
    }]);
    let _ = store.upsert_channels(&[ChannelRecord {
        id: general.into(),
        team_id: "demo-nw-team".into(),
        name: "General".into(),
        membership_type: Some("standard".into()),
        last_message_at: Some(at(1, 15, 0)),
        unread: false,
    }]);
    let messages = vec![
        message(
            olivia_chat,
            ME_PAIR,
            at(1, 16, 40),
            "<p>Thanks for adding me to the tenant!</p>",
        ),
        message(
            olivia_chat,
            OLIVIA,
            at(0, 8, 55),
            "<p>Welcome aboard. Could you check the delivery dates before Friday?</p>",
        ),
        message(
            suppliers,
            RAFAEL,
            at(0, 10, 5),
            "<p>The new price list is in. Two suppliers raised their rates.</p>",
        ),
        message(
            general,
            OLIVIA,
            at(1, 15, 0),
            "<p>Hello partners 👋 This channel is for questions about orders and deliveries.</p>",
        ),
    ];
    let _ = store.upsert_messages(&messages);
    for record in &messages {
        touch(store, record);
    }
}

/// Rusty Teams' demo address of a voice message; nothing is loaded from it.
const VOICE_URL: &str = "https://eu-api.asm.skype.com/v1/objects/0-weu-d1-demo/views/audio";

/// The demo's voice message, as a file the player can open.
pub fn voice_file(folder: &std::path::Path) -> Option<std::path::PathBuf> {
    let path = folder.join("voice-message.m4a");
    let sound = include_bytes!("../../data/demo-voice.m4a");
    std::fs::write(&path, sound).ok()?;
    Some(path)
}

/// The demo channels' files (their SharePoint libraries), made up and kept in memory: New Folder
/// and Upload change them until the demo ends.
pub mod library {
    use std::collections::HashMap;
    use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

    use chrono::{DateTime, Utc};
    use graph::DriveItemVersion;
    use teams_core::DriveEntry;

    use super::{JONAS, MEI, MY_NAME, PRIYA, TOMAS, at};

    const SITE: &str = "https://example.com/sites/demo";
    const DRIVE: &str = "demo-drive";

    #[derive(Default)]
    struct Library {
        /// A folder's entries, by the folder's id.
        children: HashMap<String, Vec<DriveEntry>>,
        /// A file's versions, newest first, by the file's id; made up when first asked for.
        versions: HashMap<String, Vec<DriveItemVersion>>,
        next_id: u64,
    }

    fn state() -> MutexGuard<'static, Library> {
        static STATE: LazyLock<Mutex<Library>> = LazyLock::new(Mutex::default);
        STATE.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn entry(
        id: &str,
        name: &str,
        folder: bool,
        size: u64,
        (_, by): (&str, &str),
        modified_at: DateTime<Utc>,
    ) -> DriveEntry {
        DriveEntry {
            drive_id: DRIVE.to_owned(),
            id: id.to_owned(),
            name: name.to_owned(),
            web_url: format!("{SITE}/{id}"),
            size,
            modified_at: Some(modified_at),
            modified_by: Some(by.to_owned()),
            child_count: folder.then_some(0),
            folder_color: None,
            download_url: None,
            parent_item_id: None,
            e_tag: None,
        }
    }

    /// A file: (name, size in bytes, who changed it last, days ago).
    type Seed = (&'static str, u64, (&'static str, &'static str), i64);

    fn files(folder_id: &str, seeds: &[Seed]) -> Vec<DriveEntry> {
        seeds
            .iter()
            .map(|(name, size, by, days)| {
                let id = format!("{folder_id}-{}", name.to_lowercase().replace(' ', "-"));
                entry(&id, name, false, *size, *by, at(*days, 10, 30))
            })
            .collect()
    }

    /// Platform Team's General channel has folders and files; a few others have files, the rest
    /// nothing yet.
    fn seed(library: &mut Library, channel_id: &str, root_id: &str) {
        let mut root = Vec::new();
        match channel_id {
            "19:demo-platform-general@thread.tacv2" => {
                for (name, by, days, content) in [
                    (
                        "Design",
                        MEI,
                        3,
                        [
                            ("Dashboard mockups.pdf", 2_306_867, MEI, 3),
                            ("Status page.fig", 812_000, MEI, 8),
                        ],
                    ),
                    (
                        "Runbooks",
                        TOMAS,
                        1,
                        [
                            ("Database failover.docx", 64_300, TOMAS, 1),
                            ("Incident checklist.pdf", 205_000, JONAS, 12),
                        ],
                    ),
                ] {
                    let id = format!("{root_id}-{}", name.to_lowercase());
                    library.children.insert(id.clone(), files(&id, &content));
                    root.push(entry(&id, name, true, 0, by, at(days, 9, 15)));
                }
                root.extend(files(
                    root_id,
                    &[
                        ("Roadmap 2027.pptx", 3_412_000, PRIYA, 2),
                        ("On-call handover.docx", 91_400, JONAS, 0),
                        ("Budget.xlsx", 48_213, PRIYA, 6),
                    ],
                ));
            }
            "demo-ch-platform-deploy" => root.extend(files(
                root_id,
                &[
                    ("Release notes 1.4.2.docx", 38_900, PRIYA, 1),
                    ("Rollback plan.pdf", 120_500, TOMAS, 9),
                ],
            )),
            "demo-ch-design-general" => root.extend(files(
                root_id,
                &[
                    ("Icon set v3.zip", 12_880_000, MEI, 2),
                    ("Brand colours.pdf", 1_048_576, MEI, 20),
                ],
            )),
            _ => {}
        }
        library.children.insert(root_id.to_owned(), root);
    }

    /// The channel's folder, filled the first time.
    pub fn root(channel_id: &str, channel_name: &str) -> DriveEntry {
        let id = format!("{channel_id}-files");
        let mut library = state();
        if !library.children.contains_key(&id) {
            seed(&mut library, channel_id, &id);
        }
        let mut root = entry(&id, channel_name, true, 0, PRIYA, at(0, 9, 0));
        root.child_count = Some(library.children[&id].len() as u64);
        root
    }

    /// A folder's entries, folders with their item count.
    pub fn children(folder_id: &str) -> Vec<DriveEntry> {
        let library = state();
        let count = |id: &str| library.children.get(id).map_or(0, Vec::len) as u64;
        library
            .children
            .get(folder_id)
            .map(|entries| {
                entries
                    .iter()
                    .map(|entry| DriveEntry {
                        child_count: entry.child_count.map(|_| count(&entry.id)),
                        parent_item_id: Some(folder_id.to_owned()),
                        e_tag: Some("demo".to_owned()),
                        ..entry.clone()
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// A taken name gets a number, as SharePoint renames: "Design 1", "Budget 1.xlsx".
    fn free_name(library: &Library, parent_id: &str, name: &str, folder: bool) -> String {
        let taken = |candidate: &str| {
            library.children.get(parent_id).is_some_and(|entries| {
                entries
                    .iter()
                    .any(|entry| entry.name.eq_ignore_ascii_case(candidate))
            })
        };
        let (stem, extension) = match name.rfind('.') {
            Some(dot) if dot > 0 && !folder => name.split_at(dot),
            _ => (name, ""),
        };
        (0..)
            .map(|number| match number {
                0 => name.to_owned(),
                number => format!("{stem} {number}{extension}"),
            })
            .find(|candidate| !taken(candidate))
            .expect("the numbering never runs out")
    }

    fn add(parent_id: &str, name: &str, folder: bool, size: u64) -> DriveEntry {
        let mut library = state();
        library.next_id += 1;
        let id = format!("{parent_id}-new-{}", library.next_id);
        let name = free_name(&library, parent_id, name, folder);
        let created = entry(&id, &name, folder, size, (super::ME, MY_NAME), Utc::now());
        library
            .children
            .entry(parent_id.to_owned())
            .or_default()
            .push(created.clone());
        if folder {
            library.children.insert(id, Vec::new());
        }
        created
    }

    pub fn create_folder(parent_id: &str, name: &str) -> DriveEntry {
        add(parent_id, name, true, 0)
    }

    /// The file's versions, newest first: the current one and two older ones.
    pub fn versions(file: &DriveEntry) -> Vec<DriveItemVersion> {
        state()
            .versions
            .entry(file.id.clone())
            .or_insert_with(|| {
                [(JONAS, 0), (PRIYA, 2), (PRIYA, 5)]
                    .into_iter()
                    .enumerate()
                    .map(|(index, ((_, by), days))| {
                        (
                            index,
                            file.modified_by
                                .clone()
                                .filter(|_| index == 0)
                                .unwrap_or_else(|| by.to_owned()),
                            days,
                        )
                    })
                    .map(|(index, by, days)| DriveItemVersion {
                        id: format!("{}.0", 3 - index),
                        modified_at: file.modified_at.map(|at| at - chrono::Duration::days(days)),
                        modified_by: Some(by),
                        size: Some(file.size.saturating_sub(index as u64 * 1_500)),
                        download_url: None,
                    })
                    .collect()
            })
            .clone()
    }

    /// The contents of an older version become a new current one.
    pub fn restore(file: &DriveEntry, version_id: &str) {
        let mut listed = versions(file);
        let Some(old) = listed.iter().find(|version| version.id == version_id) else {
            return;
        };
        let restored = DriveItemVersion {
            id: format!("{}.0", listed.len() + 1),
            modified_at: Some(Utc::now()),
            modified_by: Some(MY_NAME.to_owned()),
            ..old.clone()
        };
        listed.insert(0, restored);
        state().versions.insert(file.id.clone(), listed);
    }

    /// Renames an entry, or takes it away without a `name`. False: another has the name.
    pub fn change(parent_id: &str, id: &str, name: Option<&str>) -> bool {
        let mut library = state();
        let Some(entries) = library.children.get_mut(parent_id) else {
            return true;
        };
        let Some(name) = name else {
            entries.retain(|entry| entry.id != id);
            return true;
        };
        if entries
            .iter()
            .any(|entry| entry.id != id && entry.name.eq_ignore_ascii_case(name))
        {
            return false;
        }
        if let Some(entry) = entries.iter_mut().find(|entry| entry.id == id) {
            entry.name = name.to_owned();
        }
        true
    }

    pub fn add_file(parent_id: &str, name: &str, size: u64) -> DriveEntry {
        add(parent_id, name, false, size)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn the_general_channel_has_folders_and_files() {
            let root = root("19:demo-platform-general@thread.tacv2", "General");
            assert_eq!(root.child_count, Some(5));
            let entries = children(&root.id);
            let folders: Vec<&str> = entries
                .iter()
                .filter(|entry| entry.is_folder())
                .map(|entry| entry.name.as_str())
                .collect();
            assert_eq!(folders, ["Design", "Runbooks"]);
            let design = entries.iter().find(|entry| entry.name == "Design").unwrap();
            assert_eq!(design.child_count, Some(2));
            assert_eq!(children(&design.id).len(), 2);
        }

        #[test]
        fn an_entry_is_renamed_unless_the_name_is_taken_and_deleted() {
            let root = root("demo-change-channel", "Change");
            let file = add_file(&root.id, "Plan.pdf", 10);
            add_file(&root.id, "Notes.pdf", 10);
            assert!(!change(&root.id, &file.id, Some("notes.pdf")));
            assert!(change(&root.id, &file.id, Some("plan.pdf")));
            let listed = children(&root.id);
            assert_eq!(listed[0].name, "plan.pdf");
            assert!(listed[0].can_modify_in(&root.folder()));
            let before = versions(&file);
            restore(&file, &before[2].id);
            let after = versions(&file);
            assert_eq!((after.len(), after[0].id.as_str()), (4, "4.0"));
            assert_eq!(after[0].size, before[2].size);
            assert!(change(&root.id, &file.id, None));
            assert_eq!(children(&root.id).len(), 1);
        }

        #[test]
        fn new_folders_and_uploads_show_up_under_free_names() {
            let root = root("demo-test-channel", "Test");
            assert_eq!(children(&root.id), Vec::new());
            let first = create_folder(&root.id, "Specs");
            let second = create_folder(&root.id, "specs");
            assert_eq!(
                (first.name.as_str(), second.name.as_str()),
                ("Specs", "specs 1")
            );
            add_file(&first.id, "Plan.pdf", 10);
            let again = add_file(&first.id, "Plan.pdf", 12);
            assert_eq!(again.name, "Plan 1.pdf");
            assert_eq!(again.modified_by.as_deref(), Some(MY_NAME));
            let listed = children(&root.id);
            let specs = listed.iter().find(|entry| entry.id == first.id).unwrap();
            assert_eq!(specs.child_count, Some(2));
        }
    }
}

#[cfg(test)]
mod mention_tests {
    use teams_core::MentionCandidate;

    use super::*;

    fn seeded() -> (tempfile::TempDir, Store) {
        let folder = tempfile::tempdir().unwrap();
        let store = Store::open(&folder.path().join("demo.db")).unwrap();
        seed(&store);
        (folder, store)
    }

    #[test]
    fn priya_forwards_a_post_whose_sender_the_cache_names() {
        let (_folder, store) = seeded();
        let messages = store.messages("demo-chat-priya", None, 50).unwrap();
        let forward = messages
            .iter()
            .find(|record| teams_core::is_forwarded(record))
            .expect("a forward in Priya's chat");
        let [original] = teams_core::forwards(forward).try_into().unwrap();
        assert_eq!(original.state, teams_core::ForwardState::Ready);
        assert!(original.text().starts_with("Heads-up: the build cluster"));
        assert_eq!(
            teams_core::readable_text(forward),
            "This is the window of our dry run, FYI."
        );
        let sender = original.sender_id.clone().unwrap();
        assert_eq!(original.sender_name, None);
        assert_eq!(
            store.display_names(std::slice::from_ref(&sender)).unwrap()[&sender],
            TOMAS.1
        );
        // The chat list shows the comment; a forward without one says so.
        let chat = store.chat("demo-chat-priya").unwrap().unwrap();
        assert_eq!(
            chat.last_message_preview.as_deref(),
            Some("This is the window of our dry run, FYI.")
        );
        let bare = forwarded("demo-chat-lunch", MEI, Utc::now(), "", &[forward.clone()]);
        touch(&store, &bare);
        let lunch = store.chat("demo-chat-lunch").unwrap().unwrap();
        assert_eq!(
            lunch.last_message_preview.as_deref(),
            Some(teams_core::FORWARD_PREVIEW)
        );
    }

    #[tokio::test]
    async fn a_demo_forward_lands_in_the_target_with_the_originals_oldest_first() {
        let (_folder, store) = seeded();
        let store = Arc::new(store);
        let (commands, receiver) = mpsc::unbounded_channel();
        let (events, _heard) = async_channel::unbounded();
        let running = tokio::spawn(run(store.clone(), receiver, events, false));
        // Two of Priya's messages, oldest first as the conversation sends them.
        let mut picked: Vec<MessageRecord> = store
            .messages("demo-chat-priya", None, 50)
            .unwrap()
            .into_iter()
            .filter(|record| record.sender_id.as_deref() == Some(PRIYA.0))
            .take(2)
            .collect();
        picked.sort_by(|a, b| (a.created_at, &a.message_id).cmp(&(b.created_at, &b.message_id)));
        let ids: Vec<String> = picked.into_iter().map(|record| record.message_id).collect();
        let (done, reply) = async_channel::bounded(1);
        commands
            .send(Command::Forward {
                source_conversation_id: "demo-chat-priya".to_owned(),
                target_conversation_id: "demo-chat-lunch".to_owned(),
                message_ids: ids.clone(),
                comment: "Look at **this**".to_owned(),
                done,
            })
            .unwrap();
        assert_eq!(reply.recv().await.unwrap(), Ok(()));
        let newest = store
            .messages("demo-chat-lunch", None, 50)
            .unwrap()
            .into_iter()
            .max_by_key(|record| record.created_at)
            .unwrap();
        assert_eq!(newest.sender_id.as_deref(), Some(ME));
        assert!(
            newest.body_html.contains("<b>this</b>"),
            "{}",
            newest.body_html
        );
        let originals: Vec<String> = teams_core::forwards(&newest)
            .into_iter()
            .map(|forward| forward.message_id)
            .collect();
        assert_eq!(originals, ids);
        // A message that is gone says so.
        let (done, reply) = async_channel::bounded(1);
        commands
            .send(Command::Forward {
                source_conversation_id: "demo-chat-priya".to_owned(),
                target_conversation_id: "demo-chat-lunch".to_owned(),
                message_ids: vec!["missing".to_owned()],
                comment: String::new(),
                done,
            })
            .unwrap();
        assert!(reply.recv().await.unwrap().is_err());
        drop(commands);
        running.await.unwrap();
    }

    #[test]
    fn a_demo_message_is_seen_by_those_who_wrote_after_it() {
        let (_folder, store) = seeded();
        // After the seeded messages, in whole seconds as the cache keeps them.
        let at = Utc.with_ymd_and_hms(2040, 1, 1, 12, 0, 0).unwrap();
        let mine = message("demo-chat-lunch", ME_PAIR, at, "<p>Pizza?</p>");
        store.upsert_messages(std::slice::from_ref(&mine)).unwrap();
        assert_eq!(receipt(&store, &mine), teams_core::ReceiptState::Sent);
        let answer = message("demo-chat-lunch", MEI, at + Span::minutes(1), "<p>Yes</p>");
        store
            .upsert_messages(std::slice::from_ref(&answer))
            .unwrap();
        assert_eq!(
            receipt(&store, &mine),
            teams_core::ReceiptState::Read {
                readers: vec![teams_core::ReceiptReader {
                    name: "Mei Lin".to_owned(),
                    at: answer.created_at,
                }],
                total_others: 2,
            }
        );
        // Only your own messages, and only in chats; meeting chats say Sent.
        assert_eq!(receipt(&store, &answer), teams_core::ReceiptState::Unknown);
        let meeting = message("demo-chat-sync", ME_PAIR, at, "<p>Agenda</p>");
        store
            .upsert_messages(std::slice::from_ref(&meeting))
            .unwrap();
        let reply = message("demo-chat-sync", MEI, at + Span::minutes(1), "<p>Ok</p>");
        store.upsert_messages(std::slice::from_ref(&reply)).unwrap();
        assert_eq!(receipt(&store, &meeting), teams_core::ReceiptState::Sent);
    }

    #[test]
    fn the_personal_demo_has_chats_without_files_bots_meetings_or_teams() {
        let folder = tempfile::tempdir().unwrap();
        let store = Store::open(&folder.path().join("personal.db")).unwrap();
        seed_personal(&store);
        let ids: Vec<String> = store
            .recent_chats(50)
            .unwrap()
            .into_iter()
            .map(|chat| chat.id)
            .collect();
        assert!(ids.contains(&SURPRISE_CHAT.to_owned()));
        assert!(!ids.contains(&ECHO_CHAT.to_owned()));
        assert!(!ids.contains(&"demo-chat-sync".to_owned()));
        assert_eq!(store.team("demo-team-platform").unwrap(), None);
        for id in &ids {
            for record in store.messages(id, None, 100).unwrap() {
                // A forward keeps its original; nothing else is attached.
                assert!(
                    teams_core::is_forwarded(&record)
                        || teams_core::attachments(&record).is_empty(),
                    "{id}"
                );
                assert!(teams_core::files(&record).is_empty(), "{id}");
                assert!(!record.body_html.contains("/meet/"), "{id}");
            }
        }
    }

    #[test]
    fn a_guest_org_keeps_the_app_settings_in_the_home_cache() {
        let mut orgs = Orgs {
            active: None,
            list: org_list(),
        };
        let home = open_store(&orgs).unwrap();
        orgs.active = Some(NORTHWIND_ORG.to_owned());
        let guest = open_store(&orgs).unwrap();
        crate::calls::save_device(
            &guest,
            crate::calls::INPUT_KEY,
            &calling::DeviceChoice::Device("usb-headset".into()),
        );
        assert_eq!(
            crate::calls::load_device(&home, crate::calls::INPUT_KEY),
            calling::DeviceChoice::Device("usb-headset".into())
        );
        // The org's own data stays in its cache.
        assert_ne!(
            guest.sidebar().unwrap().chats.len(),
            home.sidebar().unwrap().chats.len()
        );
    }

    #[test]
    fn the_guest_org_has_its_own_small_cache() {
        let folder = tempfile::tempdir().unwrap();
        let store = Store::open(&folder.path().join("guest.db")).unwrap();
        seed_northwind(&store);
        for id in NORTHWIND_CHATS {
            assert!(store.chat(id).unwrap().is_some_and(|chat| chat.unread));
        }
        assert!(store.chat("demo-chat-priya").unwrap().is_none());
        assert!(
            store
                .channel("19:demo-nw-general@thread.tacv2")
                .unwrap()
                .is_some()
        );
        // Northwind is a guest org with its own cache file; Contoso keeps the home one.
        let mut orgs = Orgs {
            active: None,
            list: org_list(),
        };
        assert_eq!(orgs.database_file(), "cache.sqlite3");
        orgs.activate(&orgs.list[1].clone());
        assert_eq!(
            orgs.database_file(),
            format!("cache-{NORTHWIND_ORG}.sqlite3")
        );
        assert_eq!(crate::orgs::rows(&orgs, &Default::default()).len(), 3);
    }

    fn names(found: &[MentionCandidate]) -> Vec<&str> {
        found.iter().map(MentionCandidate::display_name).collect()
    }

    #[test]
    fn a_channel_offers_itself_its_team_and_a_tag() {
        let (_folder, store) = seeded();
        let found = mention_candidates(&store, "19:demo-platform-general@thread.tacv2", "");
        assert!(
            found
                .iter()
                .any(|c| matches!(c, MentionCandidate::Channel { name, .. } if name == "General"))
        );
        assert!(
            found
                .iter()
                .any(|c| matches!(c, MentionCandidate::Team { .. }))
        );
        assert!(
            found
                .iter()
                .any(|c| matches!(c, MentionCandidate::Tag { .. }))
        );
        assert_eq!(
            names(&mention_candidates(
                &store,
                "19:demo-platform-general@thread.tacv2",
                "desi"
            )),
            ["Designers"]
        );
    }

    #[test]
    fn a_group_chat_offers_its_members_and_everyone_but_me() {
        let (_folder, store) = seeded();
        let found = mention_candidates(&store, "demo-chat-lunch", "");
        assert_eq!(
            found.first().map(MentionCandidate::display_name),
            Some("Everyone")
        );
        assert!(found.iter().all(|candidate| match candidate {
            MentionCandidate::Person(person) => person.user_id != ME,
            _ => true,
        }));
        assert!(found.len() > 1);
        assert!(!found.iter().any(MentionCandidate::is_not_in_chat));
    }

    #[test]
    fn a_group_chat_marks_people_who_are_not_in_it() {
        let (_folder, store) = seeded();
        let found = |query| mention_candidates(&store, "demo-chat-lunch", query);
        assert_eq!(names(&found("mei")), ["Mei Lin"]);
        assert!(!found("mei")[0].is_not_in_chat());
        assert_eq!(names(&found("ana")), ["Ana Costa"]);
        assert!(found("ana")[0].is_not_in_chat());
    }
}

#[cfg(test)]
mod automatic_replies_tests {
    use super::*;

    /// The only test that touches the demo mailbox, which lives for the process.
    #[test]
    fn the_demo_mailbox_takes_a_save_as_graph_does() {
        let read = automatic_replies();
        assert!(!read.on);
        let mut on = read.clone();
        on.on = true;
        on.internal = "Away  until Monday".into();
        patch_mailbox(&crate::out_of_office::body(&on));
        let read = automatic_replies();
        assert!(read.on && read.in_effect(Utc::now()));
        assert_eq!(read.internal, "Away  until Monday");
        // Off names no message: the reply stays in the mailbox, as in Outlook.
        let mut off = read.clone();
        off.on = false;
        let body = crate::out_of_office::body(&off);
        assert!(
            body["automaticRepliesSetting"]
                .get("internalReplyMessage")
                .is_none()
        );
        patch_mailbox(&body);
        let read = automatic_replies();
        assert!(!read.on);
        assert_eq!(read.internal, "Away  until Monday");
        assert_eq!(
            mailbox()["automaticRepliesSetting"]["internalReplyMessage"],
            "Away &nbsp;until Monday"
        );
    }
}
