//! Personal Teams Free sync into the store (ADR 0031 / #169).
//!
//! Uses page-fetch chatsvc/CSA on `teams.live.com`. No Graph SyncEngine.
//!
//! Ported from Rusty Teams' `crates/app-state/src/personal_sync.rs` as it is; only the events
//! differ (Conflux's [`Event`]s, and a desktop notification for a message that arrives while the
//! app runs). Keep the two in step when upstream changes its personal sync.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chatsvc::messages::MessageTransport;
use chatsvc::personal::{
    MessagesPage, PersonalCookieTransport, conversations_page_url, fetch_conversations_page,
    fetch_messages_page, fetch_thread, fetch_updates, sync_token_from_updates,
};
use chrono::{DateTime, Utc};
use futures_util::{Stream, StreamExt as _};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use session::{Session, SessionConfig, Transport};
use store::{MemberRecord, MessageRecord, Store, SyncState, UNKNOWN_USER_NAME};
use teams_core::native::{
    NativeMember, aggregator_members, chat_type, graph_chat, graph_chat_from_aggregator,
    graph_member, graph_message,
};
use teams_core::{chat_record, message_record};

use super::browser_host::BrowserHost;
use super::{Connection, Event, EventSender, emit, incoming_for};

/// Passes that ask the page whose account it shows; a page that never says is left alone.
const NAME_TRIES: u32 = 5;
const NAME_TIMEOUT: Duration = Duration::from_secs(5);
const CONNECT_RETRY: Duration = Duration::from_secs(8);
/// The longest wait between failed passes.
const SYNC_RETRY_MAX: Duration = Duration::from_secs(5 * 60);
const SYNC_INTERVAL: Duration = Duration::from_secs(8);
const CONVERSATIONS_PAGE_SIZE: usize = 200;
const MAX_CONVERSATION_PAGES: usize = 10;
/// Older pages one [`load_older`] reads at most until one brings a message the cache lacks, as the
/// work engine's `load_older`.
const MAX_EMPTY_OLDER_PAGES: usize = 5;
/// The same after a refused link: the walk starts at the newest message again and first passes
/// all that the cache has, here up to 2000 messages. What is left waits for the next scroll.
const MAX_PAGES_AFTER_REFUSAL: usize = 40;
const OWNER_ROLE: &str = "admin";
/// How many chat rows a pass keeps in its snapshot and retitles. Personal accounts hold far
/// fewer; anything beyond this still gets a per-chat read instead of being dropped.
const TRACKED_CHATS: usize = 500;
const META_USER_ID: &str = "me_user_id";
const META_DISPLAY_NAME: &str = "me_display_name";
// "me_tenant_id" could hold another member tenant than the home one, before the home tenant
// was told apart from them.
const META_TENANT_ID: &str = "me_home_tenant_id";
/// Chats whose newest messages still have to be read. Kept over a restart: the chat row already
/// names the new message, so nothing else would tell that reading it failed.
const META_TO_READ: &str = "personal.chats_to_read";
/// The rosters of the last run. Reading them all takes many seconds with a hundred chats.
const META_ROSTERS: &str = "personal.rosters";
/// Member names can change without a new roster version, so rosters this old are read again, a few
/// in each pass.
const ROSTER_MAX_AGE: chrono::Duration = chrono::Duration::days(1);
const MAX_READ_WAIT: Duration = Duration::from_secs(60 * 60);
/// What a chat row takes from the thread when the chat list leaves it out.
const THREAD_PROPERTIES: [&str; 5] = [
    "topic",
    "picture",
    "createdat",
    "productThreadType",
    "threadType",
];
/// How often chats are read again although their newest message is the same. Catches an edit or a
/// reaction in the chats where the store cannot tell.
const REREAD_INTERVAL: Duration = Duration::from_secs(5 * 60);
const META_CSA_SYNC_TOKEN: &str = "personal.csa_sync_token.v2";

/// How many requests a pass has open at a time. Each lane is its own connection to the page, so
/// the pass neither waits for calls, presence and sends nor holds them up.
const LANES: usize = 4;

type Lanes = [PersonalCookieTransport; LANES];

fn lanes(session: &Session) -> Lanes {
    std::array::from_fn(|_| PersonalCookieTransport::new(&session.with_independent_page_queue()))
}

/// Runs `fetch` for every chat, [`LANES`] at a time, started in the order of `chat_ids`. Each takes
/// a lane that is free, so a slow request holds up only its own.
fn on_lanes<'a, L: Sync, T, F>(
    lanes: &'a [L; LANES],
    chat_ids: Vec<String>,
    fetch: impl Fn(&'a L, String) -> F + 'a,
) -> impl Stream<Item = T> + 'a
where
    F: Future<Output = T> + 'a,
    T: 'a,
{
    let free = Arc::new(Mutex::new(lanes.iter().collect::<Vec<_>>()));
    let fetch = Arc::new(fetch);
    futures_util::stream::iter(chat_ids)
        .map(move |chat_id| {
            let (free, fetch) = (free.clone(), fetch.clone());
            async move {
                let lane = free.lock().ok().and_then(|mut free| free.pop());
                let answer = fetch(lane.unwrap_or(&lanes[0]), chat_id).await;
                if let (Some(lane), Ok(mut free)) = (lane, free.lock()) {
                    free.push(lane);
                }
                answer
            }
        })
        .buffer_unordered(LANES)
}

/// What the server last said about a chat's newest message.
type LastMessage = (Option<i64>, Option<String>, bool);

fn last_message_of(chat: &store::ChatRecord) -> LastMessage {
    (
        chat.last_message_at.map(|at| at.timestamp_millis()),
        chat.last_message_preview.clone(),
        chat.last_message_deleted,
    )
}

#[derive(Debug, Clone, PartialEq)]
struct Roster {
    /// The [`roster_version`] the members were read at.
    version: String,
    members: Vec<NativeMember>,
    /// The thread's [`THREAD_PROPERTIES`]. `None` when the thread was not read.
    properties: Option<Value>,
    /// When the thread was read, or when a repeated read failed.
    read_at: DateTime<Utc>,
    /// The server does not give this chat any more; this is what was known before.
    refused: bool,
}

impl Roster {
    fn new(version: String, members: &[NativeMember], properties: Option<&Value>) -> Roster {
        Roster {
            version,
            members: members.to_vec(),
            properties: properties.cloned(),
            read_at: Utc::now(),
            refused: false,
        }
    }
}

type Rosters = HashMap<String, Roster>;

/// A chat whose messages could not be read: its newest message then, how often, and when last.
struct ReadFailure {
    last_message: LastMessage,
    times: u32,
    at: Instant,
}

impl ReadFailure {
    /// Doubles from one pass to an hour, so a chat that never answers is not asked on every pass.
    /// A newer message ends the wait.
    fn waits(&self, last_message: &LastMessage, elapsed: Duration) -> bool {
        let wait = SYNC_INTERVAL.saturating_mul(1 << self.times.min(9));
        self.last_message == *last_message && elapsed < wait.min(MAX_READ_WAIT)
    }
}

#[derive(Default)]
struct SyncCache {
    /// The newest message each chat had when its messages were read. The store words some
    /// previews its own way and some chats have no messages, so comparing with the store alone
    /// would read those chats again on every pass.
    read_up_to: HashMap<String, LastMessage>,
    read_up_to_since: Option<Instant>,
    read_failures: HashMap<String, ReadFailure>,
    rosters: Rosters,
    full_conversations_synced: bool,
}

/// The signed-in display name recorded by [`remember_me`], for the outbox's personal send
/// (`imdisplayname` on a posted message). Empty when sync has not run yet.
pub(crate) fn my_display_name(store: &Store) -> String {
    store
        .meta(META_DISPLAY_NAME)
        .ok()
        .flatten()
        .unwrap_or_default()
}

/// Rusty Teams' `supervise_personal`: connects the page-fetch session, hands it to `connected`
/// (commands, presence and pictures go through it), then syncs every [`SYNC_INTERVAL`].
pub(super) async fn supervise(
    store: Arc<Store>,
    transport: Arc<dyn Transport>,
    host: BrowserHost,
    wakes: super::live_backoff::Wakes,
    events: EventSender,
    connected: impl FnOnce(Session),
) {
    emit(&events, Event::Connection(Connection::Connecting));
    let session = loop {
        match Session::with_transport(transport.clone(), SessionConfig::for_personal()).await {
            Ok(session) => break session,
            Err(error) => {
                log::info!("personal Teams session not ready: {error}");
                let connection = super::live::connection_for(&error);
                emit(&events, Event::Connection(host.shown(connection)));
                super::live_backoff::sleep_or_try_again(CONNECT_RETRY, &wakes.try_again, &events)
                    .await;
            }
        }
    };
    connected(session.clone());
    let mut cache = SyncCache {
        rosters: saved_rosters(&store),
        ..Default::default()
    };
    let lanes = lanes(&session);
    let connected_at = Instant::now();
    // Messages from here on notify; what the first passes read is history.
    let notify_since = Utc::now();
    let mut first_pass = true;
    let mut shown: Option<Connection> = None;
    let mut failures = 0u32;
    let mut name_tries = NAME_TRIES;
    loop {
        let connection = match sync_once(&lanes, &store, &events, &mut cache, notify_since).await {
            Ok(()) => {
                if std::mem::take(&mut first_pass) {
                    log::info!(
                        "personal sync: first pass done {} ms after the page answered",
                        connected_at.elapsed().as_millis()
                    );
                    // Your name and id are known now: the account menu shows them (the work
                    // path's own status does this there).
                    emit(&events, Event::AvatarsChanged);
                }
                if std::mem::take(&mut failures) > 0 {
                    wakes.network_back.notify_waiters();
                }
                host.note_online();
                if name_tries > 0 {
                    name_tries -= 1;
                    if remember_account(&store, transport.as_ref()).await {
                        name_tries = 0;
                    }
                }
                Connection::Online
            }
            Err(error) => {
                failures = failures.saturating_add(1);
                // The next sign-in can be another account's.
                name_tries = NAME_TRIES;
                log::warn!("personal sync: {error}");
                let connection = connection_for(&error);
                // The teams.live.com session ended: the sign-in window opens, as on the work
                // path.
                if connection == Connection::SignIn {
                    host.sign_in_needed();
                }
                host.shown(connection)
            }
        };
        // Every eight seconds: only a change goes to the window. "Offline" always does: a Try
        // Again clicked during this pass waits for its answer.
        if shown.as_ref() != Some(&connection) || matches!(connection, Connection::Offline(_)) {
            shown = Some(connection.clone());
            emit(&events, Event::Connection(connection));
        }
        let wait = super::live_backoff::jittered(sync_wait(failures));
        if failures == 0 {
            tokio::time::sleep(wait).await;
        } else if super::live_backoff::sleep_or_try_again(wait, &wakes.try_again, &events).await {
            shown = Some(Connection::Connecting);
        }
    }
}

/// Keeps the email the signed-in page shows: Switch Account compares it with the typed one.
async fn remember_account(store: &Store, transport: &dyn Transport) -> bool {
    let name = tokio::time::timeout(NAME_TIMEOUT, transport.personal_account()).await;
    match name.ok().flatten() {
        Some(name) => store
            .set_meta(crate::switch_account::PERSONAL_NAME, &name)
            .is_ok(),
        None => false,
    }
}

/// What a failed pass shows: a sign-in that ended asks for a new one.
fn connection_for(error: &chatsvc::Error) -> Connection {
    match error {
        chatsvc::Error::Session(inner) => super::live::connection_for(inner),
        other => Connection::Offline(super::live::shorten(&other.to_string())),
    }
}

/// Every [`SYNC_INTERVAL`]; after failed passes longer each time, up to [`SYNC_RETRY_MAX`].
fn sync_wait(failures: u32) -> Duration {
    if failures == 0 {
        SYNC_INTERVAL
    } else {
        super::live_backoff::doubling(SYNC_INTERVAL, SYNC_RETRY_MAX, failures)
    }
}

async fn sync_once(
    lanes: &Lanes,
    store: &Store,
    events: &EventSender,
    cache: &mut SyncCache,
    notify_since: DateTime<Utc>,
) -> chatsvc::Result<()> {
    let max_pages = if cache.full_conversations_synced {
        1
    } else {
        MAX_CONVERSATION_PAGES
    };
    let token = store.meta(META_CSA_SYNC_TOKEN).ok().flatten();
    let csa = async {
        match fetch_updates(&lanes[0], token.as_deref()).await {
            Ok(updates) => Ok(updates),
            Err(error) if token.is_some() => {
                // A stale token must not wedge the feed; fall back to the initial sync once.
                log::warn!("personal CSA sync token was rejected: {error}");
                let _ = store.set_meta(META_CSA_SYNC_TOKEN, "0");
                fetch_updates(&lanes[0], None).await
            }
            Err(error) => Err(error),
        }
    };
    let (csa_result, conversations_result) =
        tokio::join!(csa, fetch_all_conversations(&lanes[1], max_pages));
    let mut name_hints = HashMap::new();
    let updates = match csa_result {
        Ok(updates) => {
            remember_sync_token(store, &updates);
            remember_me(store, &updates);
            infer_me_from_chats(store, &updates);
            name_hints = name_hints_from_updates(&updates);
            Ok(updates)
        }
        Err(error) => Err(error),
    };

    let conversations = match (updates, conversations_result) {
        (Ok(updates), Ok(conversations)) => {
            cache.full_conversations_synced = true;
            (Some(updates), conversations)
        }
        (Err(csa_error), Ok(conversations)) => {
            log::warn!("personal CSA updates failed, continuing with chatsvc: {csa_error}");
            cache.full_conversations_synced = true;
            (None, conversations)
        }
        (Ok(updates), Err(chatsvc_error)) => {
            log::warn!(
                "personal chatsvc conversations failed, continuing with CSA: {chatsvc_error}"
            );
            (Some(updates), Vec::new())
        }
        (Err(csa_error), Err(_)) => return Err(csa_error),
    };
    let (updates, conversations) = conversations;
    collect_name_hints_from_conversations(&conversations, &mut name_hints);

    let my_user_id = store.meta(META_USER_ID).ok().flatten().unwrap_or_default();
    let stored = StoredChats::load(store);

    let csa_chats = updates
        .as_ref()
        .map(|updates| map_csa_chats(store, updates, &my_user_id, &stored, &name_hints))
        .unwrap_or_default();
    if let Some(updates) = &updates {
        remember_listed_mris(updates);
    }
    let csa_ids_with_members: HashSet<String> = csa_chats
        .iter()
        .filter(|chat| !chat.members.is_empty())
        .map(|chat| chat.id.clone())
        .collect();
    let chatsvc_chats = map_chatsvc_conversations(
        lanes,
        store,
        &conversations,
        &my_user_id,
        &stored,
        &name_hints,
        &csa_ids_with_members,
        &mut cache.rosters,
    )
    .await;

    let mut chats = merge_chats(csa_chats, chatsvc_chats);
    listed_departures_move_the_chat(&mut chats);
    let hidden_until = collect_hidden_until(updates.as_ref(), &conversations);
    let mut hidden_ids = Vec::new();
    chats.retain(|chat| {
        let is_hidden = hidden_until.get(&chat.id).is_some_and(|&until_ms| {
            chat.last_message_at
                .is_none_or(|last| last.timestamp_millis() <= until_ms)
        });
        if is_hidden {
            hidden_ids.push(chat.id.clone());
            false
        } else {
            true
        }
    });
    let removed_hidden = if hidden_ids.is_empty() {
        0
    } else {
        store.remove_chats(&hidden_ids).unwrap_or(0)
    };
    if cache
        .read_up_to_since
        .is_none_or(|since| since.elapsed() >= REREAD_INTERVAL)
    {
        cache.read_up_to_since = Some(Instant::now());
        cache.read_up_to.clear();
    }
    let mut to_read = chats_to_read(store);
    let refresh: HashSet<_> = chats
        .iter()
        .filter(|chat| {
            let last_message = last_message_of(chat);
            let waits = cache
                .read_failures
                .get(&chat.id)
                .is_some_and(|failure| failure.waits(&last_message, failure.at.elapsed()));
            !waits
                && (to_read.contains(&chat.id)
                    || cache.read_up_to.get(&chat.id) != Some(&last_message)
                        && chat_needs_messages(stored.get(store, &chat.id).as_ref(), store, chat))
        })
        .map(|chat| chat.id.clone())
        .collect();

    to_read.extend(refresh.iter().cloned());
    set_chats_to_read(store, &to_read);
    let changed_chats: Vec<_> = chats
        .iter()
        .filter(|chat| chat_changed(stored.get(store, &chat.id).as_ref(), chat))
        .cloned()
        .collect();
    if store_changed_chats(store, &changed_chats) || removed_hidden > 0 {
        emit(events, Event::SidebarChanged);
    }

    let FetchedMessages { read, changed } =
        fetch_changed_messages(lanes, store, events, &chats, &refresh, notify_since).await;
    let fetched = read.len();
    for chat in chats.iter().filter(|chat| refresh.contains(&chat.id)) {
        if read.contains(&chat.id) {
            cache.read_failures.remove(&chat.id);
            continue;
        }
        let last_message = last_message_of(chat);
        let times = cache
            .read_failures
            .get(&chat.id)
            .filter(|failure| failure.last_message == last_message)
            .map_or(0, |failure| failure.times + 1);
        let failure = ReadFailure {
            last_message,
            times,
            at: Instant::now(),
        };
        cache.read_failures.insert(chat.id.clone(), failure);
    }
    to_read.retain(|chat_id| !read.contains(chat_id));
    set_chats_to_read(store, &to_read);
    cache.read_up_to.extend(
        chats
            .iter()
            .filter(|chat| read.contains(&chat.id))
            .map(|chat| (chat.id.clone(), last_message_of(chat))),
    );
    // Names only arrive with messages, so a pass that fetched nothing has nothing to retitle.
    // Previews are filled from the stored messages on every pass, for a chat that still has a
    // blank preview or a deleted latest message.
    let retitled = fetched > 0 && enrich_titles_from_messages(store, &my_user_id);
    let previews_changed = backfill_missing_previews(store, &to_read);
    // Unread counts are counted from the stored messages, so new or changed ones (an edit, a
    // deletion) reload the chat list too.
    if retitled || previews_changed || changed {
        emit(events, Event::SidebarChanged);
    }
    Ok(())
}

async fn fetch_all_conversations(
    transport: &PersonalCookieTransport,
    max_pages: usize,
) -> chatsvc::Result<Vec<Value>> {
    let mut all = Vec::new();
    let mut next_url = Some(conversations_page_url(CONVERSATIONS_PAGE_SIZE));
    for _ in 0..max_pages {
        let Some(url) = next_url.take() else {
            break;
        };
        let page = fetch_conversations_page(transport, &url).await?;
        if page.conversations.is_empty() {
            break;
        }
        all.extend(page.conversations);
        next_url = page.next_url;
    }
    Ok(all)
}

fn timestamp_ms_field(value: &Value, key: &str) -> Option<i64> {
    let field = value.get(key)?;
    let ms = field
        .as_i64()
        .or_else(|| field.as_str().and_then(|text| text.trim().parse().ok()))?;
    (ms > 0).then_some(ms)
}

fn hidden_until_from_chat(chat: &Value) -> Option<i64> {
    let props = chat.get("properties");
    [
        timestamp_ms_field(chat, "historyHiddenTime"),
        timestamp_ms_field(chat, "clearHistoryTime"),
        props.and_then(|p| timestamp_ms_field(p, "historyHiddenTime")),
        props.and_then(|p| timestamp_ms_field(p, "clearHistoryTime")),
    ]
    .into_iter()
    .flatten()
    .max()
}

/// Collects `historyHiddenTime` / `clearHistoryTime` (epoch ms) from CSA updates and chatsvc
/// conversations so hidden/cleared personal chats stay out of the list until a newer message
/// arrives (matching `hidden_chats.rs` for work accounts).
fn collect_hidden_until(updates: Option<&Value>, conversations: &[Value]) -> HashMap<String, i64> {
    let mut hidden: HashMap<String, i64> = HashMap::new();
    let csa_chats = updates
        .and_then(|u| u.get("chats"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten();
    for chat in csa_chats.chain(conversations.iter()) {
        let Some(id) = chat.get("id").and_then(Value::as_str) else {
            continue;
        };
        if let Some(until_ms) = hidden_until_from_chat(chat) {
            hidden
                .entry(id.to_owned())
                .and_modify(|existing| *existing = (*existing).max(until_ms))
                .or_insert(until_ms);
        }
    }
    hidden
}

/// A chat's people and its bots, named from `name_hints` where the listing leaves the name out.
fn graph_people(
    members: Vec<NativeMember>,
    name_hints: &HashMap<String, String>,
) -> (Vec<Value>, Vec<Value>) {
    let (bots, people): (Vec<_>, Vec<_>) = members.into_iter().partition(NativeMember::is_bot);
    let named = |members: Vec<NativeMember>| {
        members
            .into_iter()
            .map(|mut member| {
                if member.name.is_none() {
                    member.name = name_hints.get(&member.user_id).cloned();
                }
                graph_member(&member, None)
            })
            .collect()
    };
    (named(people), named(bots))
}

/// Turns the CSA `chats` array into store rows.
fn map_csa_chats(
    store: &Store,
    updates: &Value,
    my_user_id: &str,
    stored: &StoredChats,
    name_hints: &HashMap<String, String>,
) -> Vec<store::ChatRecord> {
    updates
        .get("chats")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|chat| {
            let (members, bots) = graph_people(aggregator_members(chat), name_hints);
            let graph = graph_chat_from_aggregator(chat, members, bots)?;
            let mut record = chat_record(&graph, my_user_id);
            record.read_from_server = false;
            keep_local_read(stored.get(store, &record.id).as_ref(), &mut record);
            Some(record)
        })
        .collect()
}

/// The server will not give this chat, so asking again is no use.
fn refused(error: &chatsvc::Error) -> bool {
    matches!(
        error,
        chatsvc::Error::AccessDenied
            | chatsvc::Error::Session(session::Error::Api {
                status: 403 | 404,
                ..
            })
    )
}

/// Changes when the members, the name or the picture of a chat do. Empty when the list does not
/// tell.
fn roster_version(conversation: &Value) -> String {
    let thread = &conversation["threadProperties"];
    match thread.get("rosterVersion") {
        Some(version) => json!([version, thread["topic"], thread["picture"]]).to_string(),
        None => String::new(),
    }
}

fn used_properties(properties: &Value) -> Value {
    THREAD_PROPERTIES
        .iter()
        .filter_map(|key| Some(((*key).to_owned(), properties.get(key)?.clone())))
        .collect::<serde_json::Map<_, _>>()
        .into()
}

/// The listed chats with the oldest rosters past [`ROSTER_MAX_AGE`], at most one per lane.
fn old_rosters(
    rosters: &Rosters,
    conversations: &[Value],
    csa_ids_with_members: &HashSet<String>,
) -> HashSet<String> {
    let before = Utc::now() - ROSTER_MAX_AGE;
    let mut old: Vec<_> = conversations
        .iter()
        .filter_map(|conversation| {
            let chat_id = conversation.get("id").and_then(Value::as_str)?;
            let roster = rosters.get(chat_id)?;
            let needed = !roster.version.is_empty() && !csa_ids_with_members.contains(chat_id);
            (needed && roster.read_at < before).then(|| (roster.read_at, chat_id.to_owned()))
        })
        .collect();
    old.sort();
    old.into_iter()
        .take(LANES)
        .map(|(_, chat_id)| chat_id)
        .collect()
}

/// A roster with the exact account of each member. Calls and presence need it, and the app learns
/// it only from the roster itself.
#[derive(Serialize, Deserialize)]
struct SavedRoster {
    version: String,
    members: Vec<NativeMember>,
    accounts: Vec<String>,
    properties: Value,
    read_at: DateTime<Utc>,
}

fn saved_rosters(store: &Store) -> Rosters {
    let saved: HashMap<String, SavedRoster> = store
        .meta(META_ROSTERS)
        .ok()
        .flatten()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    saved
        .into_iter()
        .map(|(chat_id, roster)| {
            for account in &roster.accounts {
                chatsvc::personal::remember_mri(account);
            }
            let roster = Roster {
                version: roster.version,
                members: roster.members,
                properties: Some(roster.properties),
                read_at: roster.read_at,
                refused: false,
            };
            (chat_id, roster)
        })
        .collect()
}

/// Leaves out chats the server refused: the next run asks for them again.
fn save_rosters(store: &Store, rosters: &Rosters) {
    let read: HashMap<&String, SavedRoster> = rosters
        .iter()
        .filter(|(_, roster)| !roster.version.is_empty() && !roster.refused)
        .filter_map(|(chat_id, roster)| {
            let saved = SavedRoster {
                version: roster.version.clone(),
                members: roster.members.clone(),
                accounts: roster
                    .members
                    .iter()
                    .map(|member| chatsvc::personal::mri_for_user_id(&member.user_id))
                    .collect(),
                properties: roster.properties.clone()?,
                read_at: roster.read_at,
            };
            Some((chat_id, saved))
        })
        .collect();
    if let Ok(text) = serde_json::to_string(&read) {
        let _ = store.set_meta(META_ROSTERS, &text);
    }
}

/// Turns consumer `chatsvc/consumer/v1/users/ME/conversations` rows into store rows, fetching
/// `threads/{id}` rosters when a `19:…` thread is new or its `rosterVersion` changed.
#[allow(clippy::too_many_arguments)]
async fn map_chatsvc_conversations(
    lanes: &Lanes,
    store: &Store,
    conversations: &[Value],
    my_user_id: &str,
    stored: &StoredChats,
    name_hints: &HashMap<String, String>,
    csa_ids_with_members: &HashSet<String>,
    rosters: &mut Rosters,
) -> Vec<store::ChatRecord> {
    let old_rosters = old_rosters(rosters, conversations, csa_ids_with_members);
    let unknown_rosters = conversations
        .iter()
        .filter(|conversation| personal_chat_type(conversation, None).is_some())
        .filter_map(|conversation| {
            let chat_id = conversation.get("id").and_then(Value::as_str)?;
            let version = roster_version(conversation);
            let known = !chat_id.starts_with("19:")
                || csa_ids_with_members.contains(chat_id)
                || !old_rosters.contains(chat_id)
                    && rosters
                        .get(chat_id)
                        .is_some_and(|roster| roster.version == version)
                || version.is_empty()
                    && stored
                        .get(store, chat_id)
                        .is_some_and(|existing| !existing.members.is_empty());
            (!known).then(|| chat_id.to_owned())
        })
        .collect();
    let mut threads: HashMap<String, chatsvc::Result<Value>> =
        on_lanes(lanes, unknown_rosters, async |lane, chat_id: String| {
            let thread = fetch_thread(lane, &chat_id).await;
            (chat_id, thread)
        })
        .collect()
        .await;
    let rosters_read = !threads.is_empty();
    let mut records = Vec::new();
    for conversation in conversations {
        let Some(chat_id) = conversation.get("id").and_then(Value::as_str) else {
            continue;
        };
        if personal_chat_type(conversation, None).is_none() {
            continue;
        }
        let stored_chat = stored.get(store, chat_id);
        let (members, thread_properties) =
            if chat_id.starts_with("19:") && !csa_ids_with_members.contains(chat_id) {
                let version = roster_version(conversation);
                if let Some(roster) = rosters.get(chat_id)
                    && roster.version == version
                    && !threads.contains_key(chat_id)
                {
                    (roster.members.clone(), roster.properties.clone())
                } else if version.is_empty()
                    && let Some(existing) = stored_chat
                        .as_ref()
                        .filter(|existing| !existing.members.is_empty())
                {
                    let reused = stored_native_members(existing);
                    rosters.insert(chat_id.to_owned(), Roster::new(version, &reused, None));
                    (reused, None)
                } else {
                    let thread = match threads.remove(chat_id) {
                        Some(thread) => thread,
                        None => fetch_thread(&lanes[0], chat_id).await,
                    };
                    match thread {
                        Ok(thread) => {
                            let parsed = personal_thread_members(&thread);
                            let props = thread.get("properties").map(used_properties);
                            let roster = Roster::new(version, &parsed, props.as_ref());
                            rosters.insert(chat_id.to_owned(), roster);
                            (parsed, props)
                        }
                        Err(error) => {
                            log::warn!("personal thread roster for {chat_id}: {error}");
                            let fallback = rosters
                                .get(chat_id)
                                .map(|roster| (roster.members.clone(), roster.properties.clone()))
                                .unwrap_or_else(|| {
                                    let preserved = stored_chat
                                        .as_ref()
                                        .map(stored_native_members)
                                        .unwrap_or_default();
                                    (preserved, None)
                                });
                            if refused(&error) {
                                let roster = Roster {
                                    refused: true,
                                    ..Roster::new(version, &fallback.0, fallback.1.as_ref())
                                };
                                rosters.insert(chat_id.to_owned(), roster);
                            } else if let Some(roster) = rosters.get_mut(chat_id) {
                                roster.read_at = Utc::now();
                            }
                            fallback
                        }
                    }
                }
            } else if chat_id.starts_with("8:") {
                chatsvc::personal::remember_mri(chat_id);
                let mut list = Vec::new();
                if !my_user_id.is_empty() {
                    list.push(NativeMember {
                        user_id: my_user_id.to_owned(),
                        owner: false,
                        name: name_hints.get(my_user_id).cloned(),
                    });
                }
                let peer_id = chatsvc::graph_events::user_id(chat_id);
                if !peer_id.is_empty() && peer_id != my_user_id {
                    list.push(NativeMember {
                        user_id: peer_id.to_owned(),
                        owner: false,
                        name: name_hints.get(peer_id).cloned(),
                    });
                }
                (list, None)
            } else {
                (Vec::new(), None)
            };

        if let Some(record) = chat_record_from_conversation(
            conversation,
            thread_properties.as_ref(),
            members,
            name_hints,
            my_user_id,
            stored_chat.as_ref(),
        ) {
            records.push(record);
        }
    }
    if rosters_read {
        save_rosters(store, rosters);
    }
    records
}

fn chat_record_from_conversation(
    conversation: &Value,
    thread_properties: Option<&Value>,
    members: Vec<NativeMember>,
    name_hints: &HashMap<String, String>,
    my_user_id: &str,
    stored: Option<&store::ChatRecord>,
) -> Option<store::ChatRecord> {
    let kind = personal_chat_type(conversation, thread_properties)?;
    let mut normalized = conversation.clone();
    let props = normalized
        .as_object_mut()?
        .entry("threadProperties")
        .or_insert_with(|| json!({}));
    if !props.is_object() {
        *props = json!({});
    }
    if let (Some(target), Some(extra)) = (
        props.as_object_mut(),
        thread_properties.and_then(Value::as_object),
    ) {
        for key in THREAD_PROPERTIES {
            if !target.contains_key(key)
                && let Some(value) = extra.get(key)
            {
                target.insert(key.to_owned(), value.clone());
            }
        }
    }
    if let Some(target) = props.as_object_mut() {
        let product = match kind {
            "oneOnOne" => "OneToOneChat",
            "meeting" => "Meeting",
            _ => "Chat",
        };
        target.insert("productThreadType".to_owned(), json!(product));
        if kind == "oneOnOne" {
            target.remove("topic");
        }
    }
    let (members, bots) = graph_people(members, name_hints);
    let mut graph = graph_chat(&normalized, members, bots)?;
    if let Some(viewpoint) = &mut graph.viewpoint {
        // Reading a chat of a personal account sends no bookmark, so a mark would never go.
        viewpoint.bookmark = None;
    }
    let mut record = chat_record(&graph, my_user_id);
    record.read_from_server = false;
    if thread_properties.is_none() && record.picture_url.is_none() {
        if let Some(existing) = stored {
            record.picture_url = existing.picture_url.clone();
            record.picture_known = existing.picture_known;
        } else {
            record.picture_known = false;
        }
    }
    keep_local_read(stored, &mut record);
    Some(record)
}

fn stored_native_members(chat: &store::ChatRecord) -> Vec<NativeMember> {
    chat.members
        .iter()
        .chain(&chat.bots)
        .filter_map(|member| {
            let user_id = member.user_id.as_ref()?.clone();
            let name =
                (!is_placeholder_name(&member.display_name)).then(|| member.display_name.clone());
            Some(NativeMember {
                user_id,
                owner: false,
                name,
            })
        })
        .collect()
}

/// Stores the changed chats and says whether the store now holds any of them differently. The
/// store keeps some of what a listing names (an older line, one it cannot read), so a chat it
/// keeps as it was does not reload the chat list. The store compares each row in its write, so a
/// write the app made meanwhile (a chat marked unread) is not missed.
fn store_changed_chats(store: &Store, chats: &[store::ChatRecord]) -> bool {
    if chats.is_empty() {
        return false;
    }
    match store.upsert_chats_changed(chats) {
        Ok(changed) => changed,
        Err(error) => {
            log::warn!("personal chats not stored: {error}");
            false
        }
    }
}

fn chat_changed(stored: Option<&store::ChatRecord>, incoming: &store::ChatRecord) -> bool {
    let Some(stored) = stored else {
        return true;
    };
    stored.kind != incoming.kind
        || stored.title != incoming.title
        || stored.member_summary != incoming.member_summary
        || stored.members != incoming.members
        || !same_millis(stored.last_message_at, incoming.last_message_at)
        // The store keeps the line when the listed message has none of its own (a call, a
        // departure, a rename); its newer time still counts above.
        || (!incoming.keeps_stored_preview
            && (!same_millis(stored.preview_at, incoming.preview_at)
                || stored.last_message_preview != incoming.last_message_preview
                || stored.last_message_deleted != incoming.last_message_deleted))
        || !same_millis(stored.last_read_at, incoming.last_read_at)
        // The store keeps the unread state when the listed message is a system event.
        || (!incoming.last_event_system && stored.unread != incoming.unread)
        // The store takes the picture only from a listing that knows it, and does not keep
        // whether it did.
        || (incoming.picture_known && stored.picture_url != incoming.picture_url)
}

/// Classifies a consumer chatsvc conversation into `"oneOnOne"`, `"group"`, `"meeting"`, or
/// `None` for channels and service streams (`48:notifications`, `topic`, `space`).
fn personal_chat_type(
    conversation: &Value,
    thread_properties: Option<&Value>,
) -> Option<&'static str> {
    let id = conversation.get("id").and_then(Value::as_str)?;
    if id == chatsvc::personal::NOTES_CONVERSATION_ID {
        return Some("oneOnOne");
    }
    if id.starts_with("48:") || id.ends_with("@thread.tacv2") {
        return None;
    }
    if id.starts_with("8:") {
        return Some("oneOnOne");
    }
    let props = conversation.get("threadProperties").or(thread_properties);
    let thread_type = props
        .and_then(|props| props.get("threadType"))
        .or_else(|| thread_properties.and_then(|props| props.get("threadType")))
        .and_then(Value::as_str);
    if matches!(thread_type, Some("topic" | "space")) {
        return None;
    }
    let product_type = props
        .and_then(|props| props.get("productThreadType"))
        .or_else(|| thread_properties.and_then(|props| props.get("productThreadType")))
        .and_then(Value::as_str);
    match product_type {
        Some("OneToOneChat" | "TeamsForLifeOneToOneChat" | "ConsumerOneToOneChat") => {
            return Some("oneOnOne");
        }
        Some("Meeting") => return Some("meeting"),
        Some("Chat" | "TeamsForLifeGroupChat" | "ConsumerGroupChat") => return Some("group"),
        Some(_) => return None,
        None => {}
    }
    let is_one_on_one = props
        .and_then(|props| props.get("isOneOnOne"))
        .or_else(|| thread_properties.and_then(|props| props.get("isOneOnOne")))
        .is_some_and(|value| {
            value.as_bool() == Some(true)
                || value
                    .as_str()
                    .is_some_and(|text| text.eq_ignore_ascii_case("true"))
        });
    if is_one_on_one || thread_type == Some("oneOnOne") {
        return Some("oneOnOne");
    }
    if let Some(kind) = chat_type(conversation) {
        return Some(kind);
    }
    if id.starts_with("19:") {
        let topic_empty = props
            .and_then(|props| props.get("topic"))
            .or_else(|| thread_properties.and_then(|props| props.get("topic")))
            .and_then(Value::as_str)
            .is_none_or(|topic| topic.trim().is_empty());
        let two_members = props
            .and_then(|props| props.get("memberCount"))
            .and_then(|value| {
                value
                    .as_u64()
                    .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
            })
            == Some(2);
        if id.starts_with("19:uni01_") && topic_empty && two_members {
            return Some("oneOnOne");
        }
        return Some("group");
    }
    None
}

/// The chat list names the members of some chats, which then need no roster of their own.
fn remember_listed_mris(updates: &Value) {
    let chats = updates.get("chats").and_then(Value::as_array);
    for member in chats
        .into_iter()
        .flatten()
        .filter_map(|chat| chat.get("members").and_then(Value::as_array))
        .flatten()
    {
        if let Some(mri) = member.get("mri").and_then(Value::as_str) {
            chatsvc::personal::remember_mri(mri);
        }
    }
}

/// Parses members from `GET /api/chatsvc/consumer/v1/threads/{id}`, accepting `8:live:…`,
/// legacy Skype `8:<handle>`, and `8:orgid:…` MRIs.
fn personal_thread_members(thread: &Value) -> Vec<NativeMember> {
    thread
        .get("members")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|member| {
            let mri = member
                .get("id")
                .or_else(|| member.get("mri"))
                .and_then(Value::as_str)?;
            if !mri.starts_with("8:") {
                return None;
            }
            let user_id = chatsvc::graph_events::user_id(mri);
            if user_id.is_empty() {
                return None;
            }
            chatsvc::personal::remember_mri(mri);
            Some(NativeMember {
                user_id: user_id.to_owned(),
                owner: member
                    .get("role")
                    .and_then(Value::as_str)
                    .is_some_and(|role| role.eq_ignore_ascii_case(OWNER_ROLE)),
                name: member
                    .get("friendlyName")
                    .or_else(|| member.get("displayName"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned),
            })
        })
        .collect()
}

fn collect_name_hints_from_conversations(
    conversations: &[Value],
    names: &mut HashMap<String, String>,
) {
    for conversation in conversations {
        let Some(from) = conversation
            .pointer("/lastMessage/from")
            .and_then(Value::as_str)
            .map(mri_user_id)
            .filter(|id| !id.is_empty())
        else {
            continue;
        };
        if let Some(name) = conversation
            .pointer("/lastMessage/imDisplayName")
            .or_else(|| conversation.pointer("/lastMessage/imdisplayname"))
            .or_else(|| conversation.pointer("/lastMessage/fromDisplayNameInToken"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
        {
            names.entry(from).or_insert_with(|| name.to_owned());
        }
    }
}

/// A listed departure or rename keeps a work account's chat at its stored time, because the work
/// sync then reads the chat for a message sent before the event (`SyncEngine::fill_unknown_lines`).
/// Teams Free has no such read, so here the listed time still moves the chat.
fn listed_departures_move_the_chat(chats: &mut [store::ChatRecord]) {
    for chat in chats {
        chat.keeps_stored_time = false;
    }
}

/// Combines CSA and chatsvc chat rows by id, keeping richer members/titles and the newer preview.
fn merge_chats(
    csa_chats: Vec<store::ChatRecord>,
    chatsvc_chats: Vec<store::ChatRecord>,
) -> Vec<store::ChatRecord> {
    let mut by_id: HashMap<String, store::ChatRecord> = HashMap::new();
    let mut order: Vec<String> = Vec::new();
    for chat in csa_chats {
        order.push(chat.id.clone());
        by_id.insert(chat.id.clone(), chat);
    }
    for incoming in chatsvc_chats {
        match by_id.get_mut(&incoming.id) {
            Some(existing) => {
                if existing.members.is_empty() && !incoming.members.is_empty() {
                    existing.members = incoming.members;
                    if existing.member_summary.is_empty() {
                        existing.member_summary = incoming.member_summary;
                    }
                }
                if is_placeholder_name(&existing.title) && !is_placeholder_name(&incoming.title) {
                    existing.title = incoming.title;
                }
                if existing.picture_url.is_none() && incoming.picture_url.is_some() {
                    existing.picture_url = incoming.picture_url;
                    existing.picture_known = incoming.picture_known;
                }
                if incoming.last_message_at > existing.last_message_at {
                    // A newer time asks for the chat's messages. Without a message it can read
                    // (a property change, a type it cannot map), the other list's line stays
                    // and the store keeps the chat at its newest stored message, as when one
                    // list names it alone; otherwise everything that describes the newer
                    // message comes along, so the store and the change check read the line and
                    // flags of one message.
                    existing.last_message_at = incoming.last_message_at;
                    existing.unread = incoming.unread;
                    if incoming.without_last_message {
                        existing.without_last_message = true;
                    } else {
                        existing.preview_at = incoming.preview_at;
                        existing.last_message_preview = incoming.last_message_preview;
                        existing.last_message_sender_id = incoming.last_message_sender_id;
                        existing.last_message_sender_name = incoming.last_message_sender_name;
                        existing.last_message_deleted = incoming.last_message_deleted;
                        existing.last_event_system = incoming.last_event_system;
                        existing.keeps_stored_preview = incoming.keeps_stored_preview;
                        existing.without_last_message = false;
                    }
                }
                if incoming.last_read_at > existing.last_read_at {
                    existing.last_read_at = incoming.last_read_at;
                    if existing
                        .last_message_at
                        .zip(existing.last_read_at)
                        .is_some_and(|(msg, read)| read >= msg)
                    {
                        existing.unread = false;
                    }
                }
            }
            None => {
                order.push(incoming.id.clone());
                by_id.insert(incoming.id.clone(), incoming);
            }
        }
    }
    order
        .into_iter()
        .filter_map(|id| by_id.remove(&id))
        .collect()
}

fn chats_to_read(store: &Store) -> HashSet<String> {
    store
        .meta(META_TO_READ)
        .ok()
        .flatten()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn set_chats_to_read(store: &Store, chat_ids: &HashSet<String>) {
    if *chat_ids != chats_to_read(store) {
        let _ = store.set_meta(META_TO_READ, &json!(chat_ids).to_string());
    }
}

/// Fetches and stores messages for the chats named by `refresh`. Returns the chats that were read,
/// and those the server refuses for good. A message from someone else that is new to the store
/// and sent after `notify_since` becomes a desktop notification.
async fn fetch_changed_messages(
    lanes: &Lanes,
    store: &Store,
    events: &EventSender,
    chats: &[store::ChatRecord],
    refresh: &HashSet<String>,
    notify_since: DateTime<Utc>,
) -> FetchedMessages {
    let me = store.meta(META_USER_ID).ok().flatten();
    let mut read = HashSet::new();
    let mut changed = false;
    let mut wanted: Vec<_> = chats
        .iter()
        .filter(|chat| refresh.contains(&chat.id))
        .collect();
    wanted.sort_by_key(|chat| std::cmp::Reverse(chat.last_message_at));
    let wanted = wanted.into_iter().map(|chat| chat.id.clone()).collect();
    let mut answers = std::pin::pin!(on_lanes(lanes, wanted, async |lane, chat_id: String| {
        let page = fetch_messages_page(lane, &chat_id, None).await;
        (chat_id, page)
    }));
    while let Some((chat_id, answer)) = answers.next().await {
        let page = match answer {
            Ok(page) => page,
            Err(error) => {
                log::warn!("personal messages for {chat_id}: {error}");
                if refused(&error) {
                    read.insert(chat_id);
                }
                continue;
            }
        };
        let records = page_records(&chat_id, &page);
        if !records.is_empty() {
            let ids: Vec<String> = records
                .iter()
                .map(|record| record.message_id.clone())
                .collect();
            let known = store.messages_by_id(&chat_id, &ids).unwrap_or_default();
            // What the store wrote, not what the read names: the store keeps what a read lacks
            // (link previews, a subject), so a message read again unchanged writes nothing.
            match store_newest_page(store, &chat_id, &page, &records) {
                Ok(written) => {
                    changed |= !written.added.is_empty() || !written.updated.is_empty();
                }
                Err(error) => {
                    log::warn!("personal messages and cursor for {chat_id} not stored: {error}");
                    continue;
                }
            }
            emit(events, Event::MessagesChanged(chat_id.clone()));
            for record in arrivals(&records, &known, notify_since) {
                if let Some(incoming) = incoming_for(store, record, me.as_deref(), &[]) {
                    emit(events, Event::Incoming(incoming));
                }
            }
        }
        read.insert(chat_id);
    }
    FetchedMessages { read, changed }
}

/// What a pass's message reads did: the chats read, and whether any message was new or changed.
struct FetchedMessages {
    read: HashSet<String>,
    changed: bool,
}

/// A page's messages as store rows.
pub(super) fn page_records(chat_id: &str, page: &MessagesPage) -> Vec<MessageRecord> {
    page.messages
        .iter()
        .filter_map(|native| {
            let graph = graph_message(chat_id, native)?;
            message_record(chat_id, &graph)
        })
        .collect()
}

/// Stores a read of a chat's newest page, whose [`page_records`] are `records`, with the paging
/// state it leads to. Returns what the store wrote.
pub(super) fn store_newest_page(
    store: &Store,
    chat_id: &str,
    page: &MessagesPage,
    records: &[MessageRecord],
) -> store::Result<store::MessageChanges> {
    let newest = records.iter().map(|record| record.created_at).max();
    let ((), written) = store.upsert_messages_with_sync_state(
        chat_id,
        records,
        false,
        |state, prior_newest, _prior_oldest| note_newest_page(state, page, newest, prior_newest),
    )?;
    Ok(written)
}

fn covered_from(page: &MessagesPage) -> Option<DateTime<Utc>> {
    page.covered_from_ms
        .and_then(DateTime::from_timestamp_millis)
}

/// Moves the paging state after a read of the newest page, whose newest message is `newest`.
/// `prior_newest` is the newest stored message before it: only a cache without `newest_seen`
/// needs it, as a message sent from here is stored without the ones before it being read.
fn note_newest_page(
    state: &mut SyncState,
    page: &MessagesPage,
    newest: Option<DateTime<Utc>>,
    prior_newest: Option<DateTime<Utc>>,
) {
    let covered = covered_from(page);
    let known = state.newest_seen.or(prior_newest);
    let gap = page.next_url.is_some()
        && matches!((covered, known), (Some(covered), Some(known)) if covered > known);
    let first_read = state.older_cursor.is_none() && state.oldest_loaded.is_none();
    if first_read || gap {
        state.older_cursor = page.next_url.clone();
        state.has_more = page.next_url.is_some();
    }
    // After a gap the older pages are read again from here, through what was missed to the
    // stored messages before it. A cache from before paging has no boundary, nor has a page that
    // holds the whole chat: a reaction moves an old message past `covered`.
    if gap || (first_read && known.is_none() && state.has_more) {
        state.oldest_loaded = covered.or(state.oldest_loaded);
    }
    state.newest_seen = state.newest_seen.max(newest);
}

/// Moves the paging state after a read of the older page at `cursor`. `oldest` is the oldest
/// message stored now. A sync that moved the cursor meanwhile wins.
fn note_older_page(
    state: &mut SyncState,
    page: &MessagesPage,
    cursor: Option<&str>,
    oldest: Option<DateTime<Utc>>,
) {
    if state.older_cursor.as_deref() != cursor {
        return;
    }
    state.older_cursor = page.next_url.clone();
    state.has_more = page.next_url.is_some();
    state.oldest_loaded = if state.has_more {
        let boundary = state.oldest_loaded.or(oldest);
        boundary.into_iter().chain(covered_from(page)).min()
    } else {
        state.oldest_loaded.into_iter().chain(oldest).min()
    };
}

/// Reads the next older page of a personal chat into the store, when the user scrolls up or a
/// message link leads further back. Pages that bring nothing to see (in a cache from before
/// paging the chat shows them already) are walked past, so one scroll brings something; behind a
/// gap a page of cached messages does, as the chat hid them. Returns what the store wrote;
/// nothing once the chat's start is stored. Rusty Teams first checks that the browser's account
/// still owns the cache; here the sync itself does not tell accounts apart either.
pub(super) async fn load_older(
    session: &Session,
    store: &Store,
    chat_id: &str,
) -> teams_core::Result<store::MessageChanges> {
    load_older_from(&PersonalCookieTransport::new(session), store, chat_id).await
}

async fn load_older_from<T: MessageTransport>(
    transport: &T,
    store: &Store,
    chat_id: &str,
) -> teams_core::Result<store::MessageChanges> {
    let mut written = store::MessageChanges::default();
    // At most one link per call: a service that refuses every link must not cost endless walks.
    let mut dropped = false;
    let mut left = MAX_EMPTY_OLDER_PAGES;
    while left > 0 {
        left -= 1;
        let state = store.sync_state(chat_id)?;
        if let Some(state) = &state
            && !state.has_more
            && state.older_cursor.is_none()
        {
            break;
        }
        let cursor = state.and_then(|state| state.older_cursor);
        let page = match fetch_messages_page(transport, chat_id, cursor.as_deref()).await {
            Err(error) if !dropped && cursor.is_some() && is_stale_link(&error) => {
                dropped = true;
                left = MAX_PAGES_AFTER_REFUSAL;
                log::info!(
                    "personal chat history: older-page link refused, starting over: {error}"
                );
                store.update_sync_state(chat_id, |latest| {
                    // A sync that moved the cursor meanwhile wins.
                    if latest.older_cursor == cursor {
                        latest.older_cursor = None;
                        latest.has_more = true;
                    }
                })?;
                continue;
            }
            page => page?,
        };
        let gap = super::history::gap(store, chat_id);
        let uncovers = gap.is_some_and(|gap| {
            let mut records = page_records(chat_id, &page).into_iter();
            records.any(|record| record.created_at < gap)
        });
        let page = store_older_page(store, chat_id, &page, cursor.as_deref())?;
        written.updated.extend(page.updated);
        if uncovers || !page.added.is_empty() {
            written.added = page.added;
            break;
        }
    }
    Ok(written)
}

/// Teams no longer answers this older-page link, so asking again cannot help: the next read walks
/// from the newest page. The work engine's `is_stale_link`; not a 403, which can pass, nor a
/// network failure.
fn is_stale_link(error: &chatsvc::Error) -> bool {
    matches!(
        error,
        chatsvc::Error::StaleLink(_)
            | chatsvc::Error::Session(session::Error::Api {
                status: 400 | 404 | 410,
                ..
            })
    )
}

/// Stores a read of the older page at `cursor` with the paging state it leads to. A newer version
/// of a message stored meanwhile stays. Returns what the store wrote.
fn store_older_page(
    store: &Store,
    chat_id: &str,
    page: &MessagesPage,
    cursor: Option<&str>,
) -> store::Result<store::MessageChanges> {
    let records = page_records(chat_id, page);
    let oldest = records.iter().map(|record| record.created_at).min();
    let ((), written) = store.upsert_messages_with_sync_state(
        chat_id,
        &records,
        true,
        |state, _prior_newest, prior_oldest| {
            let oldest = prior_oldest.into_iter().chain(oldest).min();
            note_older_page(state, page, cursor, oldest);
        },
    )?;
    Ok(written)
}

/// Backfills `last_message_preview` / `last_message_deleted` from the newest stored message
/// for personal chats whose list row arrived with no preview (such as voice notes or deleted
/// messages). Returns `true` when any chat row changed.
fn backfill_missing_previews(store: &Store, pending: &HashSet<String>) -> bool {
    let Ok(chats) = store.recent_chats(TRACKED_CHATS) else {
        return false;
    };
    let mut updated = Vec::new();
    for mut chat in chats.into_iter().filter(|chat| !pending.contains(&chat.id)) {
        let Ok(messages) = store.messages(&chat.id, None, 1) else {
            continue;
        };
        let Some(latest) = messages.first() else {
            continue;
        };
        if let Some(chat_at) = chat.last_message_at
            && latest.created_at < chat_at
        {
            continue;
        }
        if latest.deleted {
            if !chat.last_message_deleted {
                chat.last_message_deleted = true;
                chat.last_message_preview = None;
                chat.preview_at = Some(latest.created_at);
                updated.push(chat);
            }
            continue;
        }
        if !chat.last_message_deleted
            && chat
                .last_message_preview
                .as_deref()
                .is_some_and(|text| !text.trim().is_empty())
        {
            continue;
        }
        if chat.last_message_deleted
            && chat
                .last_message_at
                .is_some_and(|chat_at| latest.created_at <= chat_at)
        {
            continue;
        }
        chat.last_message_deleted = false;
        let preview = teams_core::preview_text(&latest.body_html)
            .filter(|text| !text.trim().is_empty())
            .or_else(|| {
                let files = teams_core::files(latest);
                if files
                    .iter()
                    .any(|file| file.kind == teams_core::FileKind::Image)
                {
                    Some(teams_core::IMAGE_PREVIEW.to_owned())
                } else if !files.is_empty() {
                    Some(teams_core::FILE_PREVIEW.to_owned())
                } else {
                    None
                }
            })
            .or_else(|| {
                latest
                    .attachments_json
                    .contains("application/vnd.microsoft.card.audio")
                    .then(|| teams_core::AUDIO_PREVIEW.to_owned())
            });
        if let Some(preview) = preview {
            chat.last_message_preview = Some(preview);
            chat.last_message_sender_id = latest.sender_id.clone();
            chat.last_message_sender_name = latest.sender_name.clone();
            chat.preview_at = Some(latest.created_at);
            updated.push(chat);
        }
    }
    !updated.is_empty() && store.upsert_chats(&updated).is_ok()
}

/// Keeps the delta token returned by CSA so the next pass asks only for changes.
fn remember_sync_token(store: &Store, updates: &Value) {
    if let Some(token) = sync_token_from_updates(updates) {
        let _ = store.set_meta(META_CSA_SYNC_TOKEN, &token);
    }
}

fn remember_me(store: &Store, updates: &Value) {
    if let Some(tenant) = updates
        .pointer("/metadata/tenantId")
        .or_else(|| updates.get("tenantId"))
        .and_then(Value::as_str)
    {
        let _ = store.set_meta(META_TENANT_ID, tenant);
    }
    let Some(users) = updates.get("users").and_then(Value::as_array) else {
        return;
    };
    let me = users
        .iter()
        .find(|user| {
            user.get("isMe").and_then(Value::as_bool) == Some(true)
                || user.get("isCurrentUser").and_then(Value::as_bool) == Some(true)
        })
        .or_else(|| users.first());
    let Some(me) = me else {
        return;
    };
    if let Some(mri) = me
        .get("mri")
        .or_else(|| me.get("id"))
        .and_then(Value::as_str)
    {
        let id = chatsvc::graph_events::user_id(mri);
        if !id.is_empty() {
            let _ = store.set_meta(META_USER_ID, id);
        }
    }
    if let Some(name) = me
        .get("displayName")
        .or_else(|| me.get("friendlyName"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        let _ = store.set_meta(META_DISPLAY_NAME, name);
    }
}

/// Personal CSA often omits `users[]`. A chat flagged `isLastMessageFromMe` still names us.
fn infer_me_from_chats(store: &Store, updates: &Value) {
    if store
        .meta(META_USER_ID)
        .ok()
        .flatten()
        .is_some_and(|id| !id.is_empty())
    {
        return;
    }
    let Some(chats) = updates.get("chats").and_then(Value::as_array) else {
        return;
    };
    for chat in chats {
        if chat.get("isLastMessageFromMe").and_then(Value::as_bool) != Some(true) {
            continue;
        }
        let Some(from) = chat
            .pointer("/lastMessage/from")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|from| !from.is_empty())
        else {
            continue;
        };
        let id = mri_user_id(from);
        if id.is_empty() {
            continue;
        }
        let _ = store.set_meta(META_USER_ID, &id);
        if let Some(name) = chat
            .pointer("/lastMessage/imDisplayName")
            .or_else(|| chat.pointer("/lastMessage/imdisplayname"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
        {
            let _ = store.set_meta(META_DISPLAY_NAME, name);
        }
        return;
    }
}

/// CSA members usually have no friendlyName; lastMessage and users still name people.
fn name_hints_from_updates(updates: &Value) -> HashMap<String, String> {
    let mut names = HashMap::new();
    if let Some(users) = updates.get("users").and_then(Value::as_array) {
        for user in users {
            let Some(id) = user
                .get("mri")
                .or_else(|| user.get("id"))
                .and_then(Value::as_str)
                .map(mri_user_id)
                .filter(|id| !id.is_empty())
            else {
                continue;
            };
            if let Some(name) = user
                .get("displayName")
                .or_else(|| user.get("friendlyName"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|name| !name.is_empty())
            {
                names.insert(id, name.to_owned());
            }
        }
    }
    if let Some(chats) = updates.get("chats").and_then(Value::as_array) {
        for chat in chats {
            let Some(from) = chat
                .pointer("/lastMessage/from")
                .and_then(Value::as_str)
                .map(mri_user_id)
                .filter(|id| !id.is_empty())
            else {
                continue;
            };
            if let Some(name) = chat
                .pointer("/lastMessage/imDisplayName")
                .or_else(|| chat.pointer("/lastMessage/imdisplayname"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|name| !name.is_empty())
            {
                names.entry(from).or_insert_with(|| name.to_owned());
            }
        }
    }
    names
}

fn mri_user_id(mri_or_url: &str) -> String {
    let mri = mri_or_url.rsplit('/').next().unwrap_or(mri_or_url);
    chatsvc::graph_events::user_id(mri).to_owned()
}

/// CSA members ship without names; message `imdisplayname` fills them after the first fetch.
fn enrich_titles_from_messages(store: &Store, my_user_id: &str) -> bool {
    let Ok(chats) = store.recent_chats(TRACKED_CHATS) else {
        return false;
    };
    // One lookup for every member instead of one query per chat.
    let mut wanted: Vec<String> = chats
        .iter()
        .flat_map(|chat| {
            chat.members
                .iter()
                .filter_map(|member| member.user_id.clone())
        })
        .collect();
    wanted.sort();
    wanted.dedup();
    let names = store.display_names(&wanted).unwrap_or_default();
    let mut updated = Vec::new();
    for mut chat in chats {
        let mut members_changed = false;
        for member in &mut chat.members {
            let Some(id) = member.user_id.as_deref() else {
                continue;
            };
            if !is_placeholder_name(&member.display_name) {
                continue;
            }
            if let Some(name) = names.get(id) {
                member.display_name = name.clone();
                members_changed = true;
            }
        }
        // If a 1:1 chat already has a real title (for example from CSA), copy it onto the
        // single unnamed peer so Suggested people and profile cards stop showing «Unknown User».
        let trimmed_title = chat.title.trim();
        if chat.kind.eq_ignore_ascii_case("oneOnOne")
            && !is_placeholder_name(trimmed_title)
            && trimmed_title != "(only you)"
        {
            let other_indices: Vec<usize> = chat
                .members
                .iter()
                .enumerate()
                .filter(|(_, member)| member.user_id.as_deref() != Some(my_user_id))
                .map(|(index, _)| index)
                .collect();
            if let [only] = other_indices.as_slice()
                && is_placeholder_name(&chat.members[*only].display_name)
            {
                chat.members[*only].display_name = trimmed_title.to_owned();
                members_changed = true;
            }
        }
        let others: Vec<&MemberRecord> = chat
            .members
            .iter()
            .filter(|member| member.user_id.as_deref() != Some(my_user_id))
            .collect();
        let member_summary = others
            .iter()
            .map(|member| member.display_name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let retitle = needs_member_title(&chat.title, &chat.kind);
        let title = if retitle {
            if others.is_empty() {
                if chat.id == chatsvc::personal::NOTES_CONVERSATION_ID {
                    let me = my_display_name(store);
                    let me = me.trim();
                    if !is_placeholder_name(me) {
                        format!("{me} (You)")
                    } else {
                        "(only you)".to_owned()
                    }
                } else {
                    "(only you)".to_owned()
                }
            } else if others
                .iter()
                .all(|member| is_placeholder_name(&member.display_name))
            {
                // upsert_chats keeps a prior title when the new one is exactly «Unknown User»;
                // clear so display_title falls back to member_summary after filtering «me».
                String::new()
            } else {
                member_summary.clone()
            }
        } else {
            chat.title.clone()
        };
        if !members_changed && title == chat.title && member_summary == chat.member_summary {
            continue;
        }
        chat.title = title;
        chat.member_summary = member_summary;
        updated.push(chat);
    }
    if updated.is_empty() {
        return false;
    }
    store.upsert_chats(&updated).is_ok()
}

fn same_millis(left: Option<chrono::DateTime<Utc>>, right: Option<chrono::DateTime<Utc>>) -> bool {
    left.map(|time| time.timestamp_millis()) == right.map(|time| time.timestamp_millis())
}

/// One read of the chat table per pass. The sync asks about every chat it receives, and a
/// query per chat every eight seconds is wasted work on a laptop. Chats outside the
/// snapshot (a long history) still fall back to a single indexed read.
struct StoredChats(HashMap<String, store::ChatRecord>);

impl StoredChats {
    fn load(store: &Store) -> Self {
        let chats = store.recent_chats(TRACKED_CHATS).unwrap_or_default();
        StoredChats(
            chats
                .into_iter()
                .map(|chat| (chat.id.clone(), chat))
                .collect(),
        )
    }

    fn get(&self, store: &Store, chat_id: &str) -> Option<store::ChatRecord> {
        match self.0.get(chat_id) {
            Some(chat) => Some(chat.clone()),
            None => store.chat(chat_id).ok().flatten(),
        }
    }
}

/// Personal CSA carries no read viewpoint, so [`chat_record`] falls back to «unread when the
/// last message is not mine» and every viewed chat would flip back on the next pass. A local
/// read marker that already covers the last message keeps the chat read; a newer message
/// moves `last_message_at` past the marker, so the chat goes unread again.
fn keep_local_read(stored: Option<&store::ChatRecord>, chat: &mut store::ChatRecord) {
    let Some(local_read) = stored.and_then(|stored| stored.last_read_at) else {
        return;
    };
    if chat.last_message_at.is_some_and(|at| at > local_read) {
        return;
    }
    chat.unread = false;
    chat.last_read_at = Some(
        chat.last_read_at
            .map_or(local_read, |server| server.max(local_read)),
    );
}

/// True when this chat has no stored copy, its last-message fingerprint changed, or the
/// store has the chat row but no messages yet.
fn chat_needs_messages(
    stored: Option<&store::ChatRecord>,
    store: &Store,
    incoming: &store::ChatRecord,
) -> bool {
    let Some(stored) = stored else {
        return true;
    };
    if stored.last_message_preview != incoming.last_message_preview
        || stored.last_message_deleted != incoming.last_message_deleted
        || !same_millis(stored.last_message_at, incoming.last_message_at)
    {
        return true;
    }
    store
        .messages(&incoming.id, None, 1)
        .map(|rows| rows.is_empty())
        .unwrap_or(true)
}

/// The messages that arrived since `since`: not stored before, oldest first. Whose they are and
/// whether the chat is muted, [`incoming_for`] decides.
fn arrivals<'a>(
    records: &'a [store::MessageRecord],
    known: &HashMap<String, store::MessageRecord>,
    since: DateTime<Utc>,
) -> Vec<&'a store::MessageRecord> {
    let mut new: Vec<_> = records
        .iter()
        .filter(|record| record.created_at >= since && !known.contains_key(&record.message_id))
        .collect();
    new.sort_by_key(|record| record.created_at);
    new
}

fn is_placeholder_name(name: &str) -> bool {
    let trimmed = name.trim();
    trimmed.is_empty() || trimmed == "?" || trimmed == UNKNOWN_USER_NAME
}

fn needs_member_title(title: &str, kind: &str) -> bool {
    kind.eq_ignore_ascii_case("oneOnOne")
        || title == UNKNOWN_USER_NAME
        || title == "(only you)"
        || title.split(", ").any(|part| part == UNKNOWN_USER_NAME)
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use store::{ChatRecord, MemberRecord, MessageRecord};

    use super::*;

    #[test]
    fn members_in_the_chat_list_keep_their_exact_account() {
        remember_listed_mris(&json!({
            "chats": [{"id": "19:a", "members": [{"mri": "8:listed.skype.name"}]}, {"id": "19:b"}]
        }));
        assert_eq!(
            chatsvc::personal::mri_for_user_id("listed.skype.name"),
            "8:listed.skype.name"
        );
    }

    #[tokio::test]
    async fn lanes_run_side_by_side_in_order_and_never_more() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let (open, most) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let started = Mutex::new(Vec::new());
        let ids: Vec<String> = (0..10).map(|id| id.to_string()).collect();
        let (open, most, started) = (&open, &most, &started);
        let done: HashSet<String> =
            on_lanes(&[(); LANES], ids.clone(), async move |_, id: String| {
                started.lock().unwrap().push(id.clone());
                most.fetch_max(open.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(5)).await;
                open.fetch_sub(1, Ordering::SeqCst);
                id
            })
            .collect()
            .await;
        assert_eq!(most.load(Ordering::SeqCst), LANES);
        assert_eq!(*started.lock().unwrap(), ids);
        assert_eq!(done.len(), ids.len());
    }

    #[test]
    fn read_rosters_survive_a_restart_and_refused_ones_are_asked_again() {
        let store = Store::open_in_memory().unwrap();
        assert!(saved_rosters(&store).is_empty());
        chatsvc::personal::remember_mri("8:old.skype.ana");
        let member = NativeMember {
            user_id: "old.skype.ana".into(),
            owner: true,
            name: Some("Ana".into()),
        };
        let thread = json!({"topic": "Trip", "creator": "8:live:ana"});
        let members = [member];
        let read = Roster::new("1".into(), &members, Some(&used_properties(&thread)));
        let rosters = Rosters::from([
            ("19:read".into(), read.clone()),
            (
                "19:refused".into(),
                Roster {
                    refused: true,
                    ..read.clone()
                },
            ),
            ("19:unread".into(), Roster::new("1".into(), &members, None)),
            (
                "19:unversioned".into(),
                Roster::new(String::new(), &members, Some(&json!({}))),
            ),
        ]);
        save_rosters(&store, &rosters);
        let text = store.meta(META_ROSTERS).unwrap().unwrap();
        assert!(text.contains(r#""accounts":["8:old.skype.ana"]"#), "{text}");
        // A new run knows the account from the saved roster alone.
        let other = text.replace("old.skype.ana", "old.skype.bo");
        store.set_meta(META_ROSTERS, &other).unwrap();
        saved_rosters(&store);
        assert_eq!(
            chatsvc::personal::mri_for_user_id("old.skype.bo"),
            "8:old.skype.bo"
        );
        store.set_meta(META_ROSTERS, &text).unwrap();
        let saved = saved_rosters(&store);
        assert_eq!(saved, Rosters::from([("19:read".into(), read)]));
        assert_eq!(saved["19:read"].properties, Some(json!({"topic": "Trip"})));
        store.set_meta(META_ROSTERS, "not json").unwrap();
        assert!(saved_rosters(&store).is_empty());
    }

    #[test]
    fn the_oldest_rosters_are_read_again_a_few_at_a_time() {
        let mut rosters = Rosters::new();
        let mut listed = Vec::new();
        for days in 0..8 {
            let chat_id = format!("19:{days}");
            let mut roster = Roster::new("1".into(), &[], Some(&json!({})));
            roster.read_at = Utc::now() - chrono::Duration::days(days);
            rosters.insert(chat_id.clone(), roster);
            listed.push(json!({ "id": chat_id }));
        }
        let none = HashSet::new();
        let old = old_rosters(&rosters, &listed, &none);
        assert_eq!(
            old,
            HashSet::from(["19:4", "19:5", "19:6", "19:7"].map(str::to_owned))
        );
        assert_eq!(old_rosters(&rosters, &listed[..3], &none).len(), 2);
        assert!(old_rosters(&rosters, &listed[..1], &none).is_empty());
        let from_csa = HashSet::from(["19:7".to_owned()]);
        assert!(!old_rosters(&rosters, &listed, &from_csa).contains("19:7"));
    }

    #[test]
    fn a_chat_that_cannot_be_read_waits_longer_each_time_until_it_changes() {
        let seen: LastMessage = (Some(1), None, false);
        let waits = |times, seconds, newest: &LastMessage| {
            let failure = ReadFailure {
                last_message: seen.clone(),
                times,
                at: Instant::now(),
            };
            failure.waits(newest, Duration::from_secs(seconds))
        };
        assert!(waits(0, 1, &seen));
        assert!(!waits(0, 9, &seen));
        assert!(waits(3, 60, &seen));
        assert!(!waits(40, 60 * 60 + 1, &seen));
        assert!(!waits(3, 1, &(Some(2), None, false)));
    }

    #[test]
    fn a_roster_is_read_again_when_members_name_or_picture_change() {
        let chat = |roster: u64, topic: &str, picture: Option<&str>| json!({"threadProperties": {"rosterVersion": roster, "topic": topic, "picture": picture, "lastSequenceId": roster * 7}});
        let version = roster_version(&chat(1, "Trip", Some("URL@a")));
        assert_eq!(version, roster_version(&chat(1, "Trip", Some("URL@a"))));
        for changed in [
            chat(2, "Trip", Some("URL@a")),
            chat(1, "Trips", Some("URL@a")),
            chat(1, "Trip", None),
        ] {
            assert_ne!(version, roster_version(&changed));
        }
        assert_eq!(
            roster_version(&json!({"threadProperties": {"topic": "x"}})),
            ""
        );
    }

    #[test]
    fn chats_still_to_read_survive_a_restart() {
        let store = Store::open_in_memory().unwrap();
        assert!(chats_to_read(&store).is_empty());
        let waiting = HashSet::from(["19:a".to_owned(), "19:b".to_owned()]);
        set_chats_to_read(&store, &waiting);
        assert_eq!(chats_to_read(&store), waiting);
        set_chats_to_read(&store, &HashSet::new());
        assert!(chats_to_read(&store).is_empty());
    }

    #[tokio::test]
    async fn a_slow_request_holds_up_only_its_own_lane() {
        let lanes = [0, 1, 2, 3];
        let ids: Vec<String> = (0..12).map(|id| id.to_string()).collect();
        let used: Vec<(String, i32)> = on_lanes(&lanes, ids, async |lane, id: String| {
            let wait = if id == "0" { 200 } else { 1 };
            tokio::time::sleep(Duration::from_millis(wait)).await;
            (id, *lane)
        })
        .collect()
        .await;
        let (slow, lane) = used.last().unwrap();
        assert_eq!(slow, "0");
        assert_eq!(used.iter().filter(|(_, used)| used == lane).count(), 1);
    }

    #[test]
    fn a_chat_counts_as_read_until_its_newest_message_changes() {
        let chat = ChatRecord {
            id: "19:a".into(),
            last_message_preview: Some("hi".into()),
            ..Default::default()
        };
        let read = last_message_of(&chat);
        assert_eq!(read, last_message_of(&chat.clone()));
        let edited = ChatRecord {
            last_message_preview: Some("hi!".into()),
            ..chat.clone()
        };
        let newer = ChatRecord {
            last_message_at: Some(Utc::now()),
            ..chat.clone()
        };
        let deleted = ChatRecord {
            last_message_deleted: true,
            ..chat
        };
        for other in [edited, newer, deleted] {
            assert_ne!(read, last_message_of(&other));
        }
    }

    #[test]
    fn remember_me_reads_users_array() {
        let store = Store::open_in_memory().unwrap();
        remember_me(
            &store,
            &json!({
                "users": [{
                    "mri": "8:live:example",
                    "displayName": "Example",
                    "isMe": true
                }],
                "metadata": { "tenantId": "9188040d-6c67-4c5b-b112-36a304b66dad" }
            }),
        );
        assert_eq!(
            store.meta(META_USER_ID).unwrap().as_deref(),
            Some("example")
        );
        assert_eq!(
            store.meta(META_DISPLAY_NAME).unwrap().as_deref(),
            Some("Example")
        );
    }

    #[test]
    fn a_returned_csa_token_is_remembered_and_missing_one_keeps_it() {
        let store = Store::open_in_memory().unwrap();
        remember_sync_token(&store, &json!({"metadata": {"syncToken": "a+b/c="}}));
        assert_eq!(
            store.meta(META_CSA_SYNC_TOKEN).unwrap().as_deref(),
            Some("a+b/c=")
        );
        remember_sync_token(&store, &json!({"metadata": {}}));
        assert_eq!(
            store.meta(META_CSA_SYNC_TOKEN).unwrap().as_deref(),
            Some("a+b/c=")
        );
    }

    #[test]
    fn infer_me_from_last_message_from_me() {
        let store = Store::open_in_memory().unwrap();
        infer_me_from_chats(
            &store,
            &json!({
                "chats": [{
                    "isLastMessageFromMe": true,
                    "lastMessage": {
                        "from": "8:live:joe_10690",
                        "imDisplayName": "Joe Mild"
                    }
                }]
            }),
        );
        assert_eq!(
            store.meta(META_USER_ID).unwrap().as_deref(),
            Some("joe_10690")
        );
        assert_eq!(
            store.meta(META_DISPLAY_NAME).unwrap().as_deref(),
            Some("Joe Mild")
        );
    }

    #[test]
    fn enrich_retitles_one_on_one_from_message_names() {
        let store = Store::open_in_memory().unwrap();
        let _ = store.set_meta(META_USER_ID, "joe_10690");
        store
            .upsert_chats(&[ChatRecord {
                id: "19:uni01_example@thread.v2".into(),
                kind: "oneOnOne".into(),
                title: "Unknown User, Unknown User".into(),
                member_summary: "Unknown User, Unknown User".into(),
                members: vec![
                    MemberRecord {
                        user_id: Some("joe_10690".into()),
                        display_name: UNKNOWN_USER_NAME.into(),
                    },
                    MemberRecord {
                        user_id: Some("peer".into()),
                        display_name: UNKNOWN_USER_NAME.into(),
                    },
                ],
                ..ChatRecord::default()
            }])
            .unwrap();
        store
            .upsert_messages(&[MessageRecord {
                conversation_id: "19:uni01_example@thread.v2".into(),
                message_id: "1".into(),
                sender_id: Some("peer".into()),
                sender_name: Some("Ada Example".into()),
                body_html: "<p>hi</p>".into(),
                created_at: Utc::now(),
                ..MessageRecord::default()
            }])
            .unwrap();
        assert!(enrich_titles_from_messages(&store, "joe_10690"));
        let chat = store.chat("19:uni01_example@thread.v2").unwrap().unwrap();
        assert_eq!(chat.title, "Ada Example");
        assert_eq!(chat.member_summary, "Ada Example");
    }

    #[test]
    fn a_viewed_chat_stays_read_until_a_newer_message_arrives() {
        let store = Store::open_in_memory().unwrap();
        let last_message_at = Utc::now();
        let chat = ChatRecord {
            id: "19:viewed@thread.v2".into(),
            last_message_at: Some(last_message_at),
            ..ChatRecord::default()
        };
        store.upsert_chats(std::slice::from_ref(&chat)).unwrap();

        // CSA has no viewpoint, so the mapper calls a chat with an incoming last message unread.
        let mut incoming = ChatRecord {
            id: chat.id.clone(),
            last_message_at: Some(last_message_at),
            unread: true,
            ..ChatRecord::default()
        };
        keep_local_read(Some(&chat), &mut incoming);
        assert!(incoming.unread, "nothing read yet");

        store
            .mark_chat_read(&chat.id, last_message_at + chrono::Duration::seconds(5))
            .unwrap();
        let read = store.chat(&chat.id).unwrap().unwrap();
        keep_local_read(Some(&read), &mut incoming);
        assert!(!incoming.unread, "a local read covers the last message");

        let mut newer = incoming.clone();
        newer.last_message_at = Some(last_message_at + chrono::Duration::seconds(30));
        newer.unread = true;
        keep_local_read(Some(&read), &mut newer);
        assert!(newer.unread, "a newer message is unread again");
    }

    #[test]
    fn the_chat_snapshot_answers_known_chats_and_reads_unknown_ones() {
        let store = Store::open_in_memory().unwrap();
        let chat = ChatRecord {
            id: "19:snapshot@thread.v2".into(),
            last_message_at: Some(Utc::now()),
            ..ChatRecord::default()
        };
        store.upsert_chats(std::slice::from_ref(&chat)).unwrap();
        let snapshot = StoredChats::load(&store);
        assert!(snapshot.get(&store, &chat.id).is_some());
        assert!(snapshot.get(&store, "19:absent@thread.v2").is_none());
    }

    #[test]
    fn unchanged_chat_with_messages_skips_a_refetch() {
        let store = Store::open_in_memory().unwrap();
        let chat = ChatRecord {
            id: "19:steady@thread.v2".into(),
            last_message_at: Some(Utc::now()),
            last_message_preview: Some("hi".into()),
            ..ChatRecord::default()
        };
        store.upsert_chats(std::slice::from_ref(&chat)).unwrap();
        assert!(chat_needs_messages(None, &store, &chat));
        let known = store.chat(&chat.id).unwrap().unwrap();
        assert!(chat_needs_messages(Some(&known), &store, &chat));
        store
            .upsert_messages(&[MessageRecord {
                conversation_id: chat.id.clone(),
                message_id: "1".into(),
                body_html: "<p>hi</p>".into(),
                created_at: Utc::now(),
                ..MessageRecord::default()
            }])
            .unwrap();
        assert!(!chat_needs_messages(Some(&known), &store, &chat));
        let mut newer = chat.clone();
        newer.last_message_preview = Some("later".into());
        assert!(chat_needs_messages(Some(&known), &store, &newer));
    }

    #[test]
    fn personal_chat_type_keeps_consumer_chats_and_skips_streams_and_channels() {
        assert_eq!(
            personal_chat_type(&json!({"id": "48:notes"}), None),
            Some("oneOnOne")
        );
        assert_eq!(
            personal_chat_type(&json!({"id": "48:notifications"}), None),
            None
        );
        assert_eq!(
            personal_chat_type(&json!({"id": "19:chan@thread.tacv2"}), None),
            None
        );
        assert_eq!(
            personal_chat_type(
                &json!({"id": "19:c@thread.v2", "threadProperties": {"threadType": "topic"}}),
                None,
            ),
            None
        );
        assert_eq!(
            personal_chat_type(
                &json!({"id": "19:uni01_a@thread.v2", "threadProperties": {"productThreadType": "OneToOneChat"}}),
                None,
            ),
            Some("oneOnOne")
        );
        assert_eq!(
            personal_chat_type(
                &json!({"id": "19:uni01_b@thread.v2", "threadProperties": {"memberCount": "2"}}),
                None,
            ),
            Some("oneOnOne")
        );
        assert_eq!(
            personal_chat_type(
                &json!({"id": "19:uni01_c@thread.v2", "threadProperties": {"topic": "Trip", "memberCount": "4"}}),
                None,
            ),
            Some("group")
        );
        assert_eq!(
            personal_chat_type(&json!({"id": "8:live:peer_1"}), None),
            Some("oneOnOne")
        );
    }

    #[test]
    fn personal_thread_members_reads_legacy_skype_and_live_mris() {
        let thread = json!({
            "members": [
                {"id": "8:legacy_handle", "role": "Admin", "friendlyName": "Legacy Me"},
                {"id": "8:live:.cid.abcd1234", "role": "User", "friendlyName": "Ada Peer"},
                {"id": "28:bot-id", "role": "User"}
            ]
        });
        let members = personal_thread_members(&thread);
        assert_eq!(members.len(), 2);
        assert_eq!(members[0].user_id, "legacy_handle");
        assert!(members[0].owner);
        assert_eq!(members[0].name.as_deref(), Some("Legacy Me"));
        assert_eq!(members[1].user_id, ".cid.abcd1234");
        assert_eq!(members[1].name.as_deref(), Some("Ada Peer"));
    }

    #[test]
    fn consumer_chatsvc_conversation_maps_and_merges_with_csa() {
        let conversation = json!({
            "id": "19:uni01_example@thread.v2",
            "properties": {"consumptionhorizon": "1734000000000;1734000000000;1"},
            "threadProperties": {"productThreadType": "OneToOneChat", "rosterVersion": "3"},
            "lastMessage": {
                "id": "1734000005000",
                "messagetype": "RichText/Html",
                "content": "<p>hello</p>",
                "from": "https://teams.live.com/api/chatsvc/consumer/v1/users/ME/contacts/8:live:.cid.peer",
                "imdisplayname": "Ada Peer",
                "originalarrivaltime": "2026-12-10T10:00:00.000Z"
            }
        });
        let members = vec![
            NativeMember {
                user_id: "legacy_handle".into(),
                owner: false,
                name: Some("Legacy Me".into()),
            },
            NativeMember {
                user_id: ".cid.peer".into(),
                owner: false,
                name: None,
            },
        ];
        let mut hints = HashMap::new();
        collect_name_hints_from_conversations(std::slice::from_ref(&conversation), &mut hints);
        let chatsvc_chat = chat_record_from_conversation(
            &conversation,
            None,
            members,
            &hints,
            "legacy_handle",
            None,
        )
        .unwrap();
        assert_eq!(chatsvc_chat.kind, "oneOnOne");
        assert_eq!(chatsvc_chat.title, "Ada Peer");
        assert_eq!(chatsvc_chat.last_message_preview.as_deref(), Some("hello"));

        let csa_notes = ChatRecord {
            id: "48:notes".into(),
            kind: "oneOnOne".into(),
            title: "Notes".into(),
            ..ChatRecord::default()
        };
        let merged = merge_chats(vec![csa_notes], vec![chatsvc_chat]);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].id, "48:notes");
        assert_eq!(merged[1].id, "19:uni01_example@thread.v2");
    }

    #[test]
    fn failed_passes_wait_longer_and_an_ended_sign_in_asks_for_a_new_one() {
        assert_eq!(sync_wait(0), SYNC_INTERVAL);
        assert!(sync_wait(2) > sync_wait(1));
        assert_eq!(sync_wait(30), SYNC_RETRY_MAX);
        let ended = chatsvc::Error::Session(session::Error::LoginRequired("x".into()));
        assert_eq!(connection_for(&ended), Connection::SignIn);
    }

    #[test]
    fn only_messages_new_to_the_store_and_sent_since_the_start_notify() {
        let since = Utc::now();
        let message = |id: &str, seconds: i64| MessageRecord {
            conversation_id: "19:a".into(),
            message_id: id.into(),
            created_at: since + chrono::Duration::seconds(seconds),
            ..MessageRecord::default()
        };
        let records = [
            message("old", -60),
            message("late", 5),
            message("seen", 2),
            message("new", 1),
        ];
        let known = HashMap::from([("seen".to_owned(), message("seen", 2))]);
        let ids: Vec<_> = arrivals(&records, &known, since)
            .into_iter()
            .map(|record| record.message_id.as_str())
            .collect();
        assert_eq!(ids, ["new", "late"]);
    }

    #[test]
    fn enrich_titles_backfills_unnamed_one_on_one_peer_from_chat_title() {
        let store = Store::open_in_memory().unwrap();
        let chat = ChatRecord {
            id: "19:peer-a@thread.v2".into(),
            kind: "oneOnOne".into(),
            title: "Ada Example".into(),
            members: vec![
                MemberRecord {
                    user_id: Some("me-1".into()),
                    display_name: "Me".into(),
                },
                MemberRecord {
                    user_id: Some("peer-1".into()),
                    display_name: UNKNOWN_USER_NAME.into(),
                },
            ],
            ..ChatRecord::default()
        };
        store.upsert_chats(&[chat]).unwrap();
        assert!(enrich_titles_from_messages(&store, "me-1"));
        let updated = store.chat("19:peer-a@thread.v2").unwrap().unwrap();
        assert_eq!(updated.members[1].display_name, "Ada Example");
    }

    #[test]
    fn enrich_titles_names_notes_chat_with_display_name_and_you() {
        let store = Store::open_in_memory().unwrap();
        store.set_meta(META_DISPLAY_NAME, "Ada Example").unwrap();
        let notes = ChatRecord {
            id: chatsvc::personal::NOTES_CONVERSATION_ID.into(),
            kind: "oneOnOne".into(),
            title: "(only you)".into(),
            members: vec![MemberRecord {
                user_id: Some("me-1".into()),
                display_name: "Ada Example".into(),
            }],
            ..ChatRecord::default()
        };
        store.upsert_chats(&[notes]).unwrap();
        assert!(enrich_titles_from_messages(&store, "me-1"));
        let updated = store
            .chat(chatsvc::personal::NOTES_CONVERSATION_ID)
            .unwrap()
            .unwrap();
        assert_eq!(updated.title, "Ada Example (You)");
    }

    #[test]
    fn collect_hidden_until_reads_history_hidden_and_clear_history_times() {
        let updates = json!({
            "chats": [
                {
                    "id": "19:hidden@thread.v2",
                    "historyHiddenTime": "1700000005000"
                },
                {
                    "id": "19:visible@thread.v2"
                }
            ]
        });
        let conversations = vec![
            json!({
                "id": "19:cleared@thread.v2",
                "properties": {
                    "clearHistoryTime": "1700000009000"
                }
            }),
            json!({
                "id": "19:hidden@thread.v2",
                "properties": {
                    "historyHiddenTime": 1_700_000_004_000_i64,
                    "clearHistoryTime": 0
                }
            }),
        ];
        let hidden = collect_hidden_until(Some(&updates), &conversations);
        assert_eq!(hidden.get("19:hidden@thread.v2"), Some(&1_700_000_005_000));
        assert_eq!(hidden.get("19:cleared@thread.v2"), Some(&1_700_000_009_000));
        assert!(!hidden.contains_key("19:visible@thread.v2"));
    }

    #[test]
    fn a_listed_departure_still_moves_a_teams_free_chat() {
        let store = Store::open_in_memory().unwrap();
        let at = |hour: u32| format!("2026-12-01T{hour:02}:00:00Z").parse().ok();
        store
            .upsert_chats(&[ChatRecord {
                id: "19:g".to_owned(),
                last_message_at: at(10),
                ..ChatRecord::default()
            }])
            .unwrap();
        let mut chats = vec![ChatRecord {
            id: "19:g".to_owned(),
            last_message_at: at(11),
            keeps_stored_time: true,
            ..ChatRecord::default()
        }];
        listed_departures_move_the_chat(&mut chats);
        store.upsert_chats(&chats).unwrap();
        let chat = store.chat("19:g").unwrap().unwrap();
        assert_eq!(chat.last_message_at, at(11));
        assert_eq!(store.newest_listed_at("19:g").unwrap(), at(11));
    }

    #[test]
    fn a_merged_chat_takes_the_whole_newer_last_message() {
        let at = |time: &str| format!("2026-12-01T{time}:00Z").parse().ok();
        let text = ChatRecord {
            id: "19:g@thread.v2".to_owned(),
            last_message_at: at("10:00"),
            preview_at: at("10:00"),
            last_message_preview: Some("hello".to_owned()),
            last_message_sender_id: Some("u".to_owned()),
            ..ChatRecord::default()
        };
        let call = ChatRecord {
            id: text.id.clone(),
            last_message_at: at("11:00"),
            last_event_system: true,
            keeps_stored_preview: true,
            ..ChatRecord::default()
        };

        // The message list names the newer call: its flags come along with its time.
        let merged = merge_chats(vec![text.clone()], vec![call.clone()]).remove(0);
        assert!(merged.keeps_stored_preview && merged.last_event_system);
        assert_eq!(merged.last_message_sender_id, None);
        let store = store::Store::open_in_memory().unwrap();
        store.upsert_chats(&[text.clone()]).unwrap();
        store.upsert_chats(&[merged.clone()]).unwrap();
        let stored = store.chat(&text.id).unwrap();
        assert_eq!(
            stored.as_ref().unwrap().last_message_preview.as_deref(),
            Some("hello")
        );
        assert!(!chat_changed(stored.as_ref(), &merged));

        // The other way round, a newer text does not keep the call's flags.
        let later = ChatRecord {
            last_message_at: at("12:00"),
            preview_at: at("12:00"),
            last_message_preview: Some("later".to_owned()),
            ..text
        };
        let merged = merge_chats(
            vec![ChatRecord {
                without_last_message: true,
                ..call
            }],
            vec![later.clone()],
        )
        .remove(0);
        assert!(!merged.keeps_stored_preview && !merged.last_event_system);
        assert!(!merged.without_last_message);
        assert_eq!(merged.last_message_preview.as_deref(), Some("later"));
        assert_eq!(merged.last_message_sender_id.as_deref(), Some("u"));

        // A newer time without a message (a property change) leaves the line, and the store
        // keeps the chat at its newest message, as when one list names it alone.
        let without_message = ChatRecord {
            id: later.id.clone(),
            last_message_at: at("13:00"),
            without_last_message: true,
            ..ChatRecord::default()
        };
        let merged = merge_chats(vec![later.clone()], vec![without_message]).remove(0);
        assert_eq!(
            merged,
            ChatRecord {
                last_message_at: at("13:00"),
                without_last_message: true,
                ..later.clone()
            }
        );
        let store = store::Store::open_in_memory().unwrap();
        store.upsert_chats(&[later.clone()]).unwrap();
        store
            .upsert_messages(&[MessageRecord {
                conversation_id: later.id.clone(),
                message_id: "later".into(),
                sender_id: Some("u".into()),
                body_html: "<p>later</p>".into(),
                created_at: at("12:00").unwrap(),
                ..MessageRecord::default()
            }])
            .unwrap();
        store.upsert_chats(&[merged]).unwrap();
        let stored = store.chat(&later.id).unwrap().unwrap();
        assert_eq!(stored.last_message_at, at("12:00"));
        assert_eq!(stored.last_message_preview.as_deref(), Some("later"));
    }

    #[test]
    fn a_listed_call_after_the_line_is_no_change_on_the_next_pass() {
        let store = store::Store::open_in_memory().unwrap();
        let listed = |preview: serde_json::Value| -> ChatRecord {
            let chat: graph::Chat = serde_json::from_value(json!({
                "id": "19:g@thread.v2",
                "chatType": "group",
                "topic": "Planning",
                "lastMessagePreview": preview,
            }))
            .unwrap();
            teams_core::chat_record(&chat, "me")
        };
        let message = listed(json!({
            "id": "1", "messageType": "message", "createdDateTime": "2026-12-01T10:00:00Z",
            "body": {"contentType": "text", "content": "hello"}, "from": {"user": {"id": "u"}},
        }));
        store.upsert_chats(&[message]).unwrap();
        let call = listed(json!({
            "id": "2", "messageType": "systemEventMessage", "createdDateTime": "2026-12-01T11:00:00Z",
            "eventDetail": {
                "@odata.type": "#microsoft.graph.callEndedEventMessageDetail",
                "callId": "c",
                "callDuration": "PT1M",
            },
        }));
        let stored = store.chat("19:g@thread.v2").unwrap();
        assert!(chat_changed(stored.as_ref(), &call));
        store.upsert_chats(&[call.clone()]).unwrap();
        let stored = store.chat("19:g@thread.v2").unwrap();
        assert_eq!(
            stored.as_ref().unwrap().last_message_preview.as_deref(),
            Some("hello")
        );
        assert!(!chat_changed(stored.as_ref(), &call));
    }

    #[test]
    fn a_listed_group_picture_is_no_change_on_the_next_pass() {
        let store = store::Store::open_in_memory().unwrap();
        let listed = |picture: Option<&str>| -> ChatRecord {
            let chat: graph::Chat = serde_json::from_value(json!({
                "id": "19:g@thread.v2",
                "chatType": "group",
                "topic": "Planning",
                "pictureUrl": picture,
                "pictureKnown": true,
            }))
            .unwrap();
            teams_core::chat_record(&chat, "me")
        };
        for picture in [None, Some("https://example.invalid/picture")] {
            let chat = listed(picture);
            store.upsert_chats(&[chat.clone()]).unwrap();
            let stored = store.chat(&chat.id).unwrap();
            assert!(!chat_changed(stored.as_ref(), &chat), "{picture:?}");
        }
        let stored = store.chat("19:g@thread.v2").unwrap();
        assert!(chat_changed(stored.as_ref(), &listed(None)));
    }

    #[test]
    fn a_chat_the_store_keeps_as_it_was_does_not_reload_the_chat_list() {
        let store = store::Store::open_in_memory().unwrap();
        let at = |time: &str| format!("2026-12-01T{time}:00Z").parse().ok();
        let chat = ChatRecord {
            id: "19:g@thread.v2".to_owned(),
            kind: "group".to_owned(),
            last_message_at: at("10:00"),
            preview_at: at("10:00"),
            last_message_preview: Some("Sent a file".to_owned()),
            ..ChatRecord::default()
        };
        assert!(store_changed_chats(&store, &[chat.clone()]));
        // A listing that names the same message but cannot read its line.
        let unreadable = ChatRecord {
            preview_at: None,
            last_message_preview: None,
            ..chat.clone()
        };
        let stored = store.chat(&chat.id).unwrap();
        assert!(chat_changed(stored.as_ref(), &unreadable));
        assert!(!store_changed_chats(&store, &[unreadable]));
        let newer = ChatRecord {
            last_message_at: at("11:00"),
            preview_at: at("11:00"),
            last_message_preview: Some("later".to_owned()),
            ..chat
        };
        assert!(store_changed_chats(&store, &[newer]));
    }

    fn at_ms(ms: i64) -> Option<DateTime<Utc>> {
        DateTime::from_timestamp_millis(ms)
    }

    fn page(covered_from_ms: i64, next_url: Option<&str>) -> MessagesPage {
        MessagesPage {
            messages: Vec::new(),
            next_url: next_url.map(str::to_owned),
            covered_from_ms: Some(covered_from_ms),
        }
    }

    #[test]
    fn a_message_sent_from_here_does_not_hide_the_ones_missed_before_it() {
        let mut state = SyncState::default();
        note_newest_page(&mut state, &page(101, Some("below 101")), at_ms(150), None);
        assert_eq!(state.oldest_loaded, at_ms(101));

        // 151 to 201 arrived, 202 was sent from here and stored; the page starts at 153.
        note_newest_page(
            &mut state,
            &page(153, Some("below 153")),
            at_ms(202),
            at_ms(202),
        );
        assert_eq!(state.older_cursor.as_deref(), Some("below 153"));
        assert_eq!(state.oldest_loaded, at_ms(153));
        assert_eq!(state.newest_seen, at_ms(202));

        // The next page reaches what was read before.
        note_older_page(
            &mut state,
            &page(103, Some("below 103")),
            Some("below 153"),
            at_ms(101),
        );
        assert_eq!(state.oldest_loaded, at_ms(103));
        // A page read for a cursor that a sync replaced changes nothing.
        let before = state.clone();
        note_older_page(&mut state, &page(51, None), Some("below 153"), at_ms(1));
        assert_eq!(state, before);
        note_older_page(&mut state, &page(3, None), Some("below 103"), at_ms(1));
        assert_eq!((state.has_more, state.oldest_loaded), (false, at_ms(1)));
    }

    #[test]
    fn a_page_with_the_whole_chat_hides_none_of_its_messages() {
        // Created at 100 and 200; a reaction moved the first one's last change to 300.
        let mut state = SyncState::default();
        note_newest_page(&mut state, &page(200, None), at_ms(200), None);
        assert_eq!((state.oldest_loaded, state.has_more), (None, false));

        // The chat grew past one page: older messages can be read, and none are hidden.
        note_newest_page(
            &mut state,
            &page(150, Some("below 150")),
            at_ms(400),
            at_ms(200),
        );
        assert_eq!((state.oldest_loaded, state.has_more), (None, true));
        assert_eq!(state.older_cursor.as_deref(), Some("below 150"));
    }

    #[test]
    fn a_page_that_reaches_the_known_messages_keeps_the_older_cursor() {
        let mut state = SyncState::default();
        note_newest_page(&mut state, &page(101, Some("below 101")), at_ms(150), None);
        note_newest_page(
            &mut state,
            &page(120, Some("below 120")),
            at_ms(170),
            at_ms(150),
        );
        assert_eq!(state.older_cursor.as_deref(), Some("below 101"));
        assert_eq!(state.oldest_loaded, at_ms(101));

        // A cache from before paging keeps showing its messages.
        let mut upgraded = SyncState::default();
        note_newest_page(
            &mut upgraded,
            &page(120, Some("below 120")),
            at_ms(170),
            at_ms(150),
        );
        assert_eq!(upgraded.oldest_loaded, None);
        assert_eq!(upgraded.older_cursor.as_deref(), Some("below 120"));
    }

    /// A page as Teams Free answers it: messages with `ids` (their times in ms), newest first.
    fn native_page(ids: &[i64], next_url: Option<&str>) -> MessagesPage {
        MessagesPage {
            messages: ids
                .iter()
                .map(|id| {
                    json!({
                        "id": id.to_string(),
                        "version": id.to_string(),
                        "originalarrivaltime": at_ms(*id).unwrap().to_rfc3339(),
                        "messagetype": "RichText/Html",
                        "content": format!("<p>{id}</p>"),
                        "from": "https://teams.live.com/v1/users/ME/contacts/8:live:ana",
                        "imdisplayname": "Ana",
                    })
                })
                .collect(),
            next_url: next_url.map(str::to_owned),
            covered_from_ms: ids.iter().min().copied(),
        }
    }

    /// Teams' answers in order, each with the link that asked for it (`None`: the newest page).
    /// A number refuses with that status.
    struct Pages(Mutex<std::collections::VecDeque<(Option<&'static str>, Result<Value, u16>)>>);

    impl MessageTransport for Pages {
        async fn send(&self, request: session::Request) -> chatsvc::Result<session::ApiResponse> {
            let next = self.0.lock().unwrap().pop_front();
            let (link, answer) = next.unwrap_or_else(|| panic!("one more read: {}", request.url));
            match link {
                Some(link) => assert!(request.url.ends_with(link), "{} for {link}", request.url),
                None => assert!(!request.url.contains("before="), "{}", request.url),
            }
            Ok(session::ApiResponse {
                status: answer.as_ref().err().copied().unwrap_or(200),
                body: answer.unwrap_or(Value::Null),
                retry_after: None,
            })
        }
    }

    /// The messages of these minutes, newest first, and the link to the page before them.
    fn answer(ids: std::ops::RangeInclusive<i64>, link: Option<&str>) -> Result<Value, u16> {
        let ids: Vec<i64> = ids.rev().collect();
        let link = link.map(|link| format!("https://teams.live.com/older?{link}"));
        Ok(json!({
            "messages": native_page(&ids, None).messages,
            "_metadata": { "backwardLink": link },
        }))
    }

    fn pages(
        answers: impl IntoIterator<Item = (Option<&'static str>, Result<Value, u16>)>,
    ) -> Pages {
        Pages(Mutex::new(answers.into_iter().collect()))
    }

    /// What the chat shows, as `ui/conversation.rs` reads it.
    fn shown(store: &Store, limit: usize) -> Vec<i64> {
        let records = store.messages(CHAT, None, limit).unwrap();
        teams_core::without_islands(records, super::super::history::gap(store, CHAT))
            .iter()
            .map(|record| record.created_at.timestamp_millis())
            .collect()
    }

    const CHAT: &str = "19:g@thread.v2";

    /// 30 messages cached, 120 more while the app was closed: the newest page has 50 of them.
    fn chat_with_a_gap() -> Store {
        let store = Store::open_in_memory().unwrap();
        let newest = |ids: std::ops::RangeInclusive<i64>, link| {
            let page = native_page(&ids.rev().collect::<Vec<_>>(), link);
            store_newest_page(&store, CHAT, &page, &page_records(CHAT, &page)).unwrap();
        };
        newest(1..=30, None);
        newest(101..=150, Some("https://teams.live.com/older?before=101"));
        store
    }

    #[tokio::test]
    async fn scrolling_up_after_a_long_absence_fills_the_chat_in_order() {
        let store = chat_with_a_gap();
        assert_eq!(shown(&store, 60), Vec::from_iter(101..=150));

        let transport = pages([
            (Some("before=101"), answer(51..=100, Some("before=51"))),
            (Some("before=51"), answer(21..=50, Some("before=21"))),
            // Only messages the cache had: they show now, so the walk stops there.
            (Some("before=21"), answer(11..=20, Some("before=11"))),
            (Some("before=11"), answer(1..=10, None)),
        ]);
        let mut before = shown(&store, 60);
        for (limit, oldest) in [(120, 51), (180, 21), (240, 11), (300, 1)] {
            load_older_from(&transport, &store, CHAT).await.unwrap();
            let now = shown(&store, limit);
            assert_eq!(now, Vec::from_iter(oldest..=150));
            // Rows come in above only, where the view keeps its place.
            assert!(now.ends_with(&before));
            before = now;
        }
        assert!(transport.0.lock().unwrap().is_empty());
        assert_eq!(super::super::history::gap(&store, CHAT), None);
        load_older_from(&transport, &store, CHAT).await.unwrap();
    }

    #[tokio::test]
    async fn a_refused_older_link_is_dropped_once_and_the_walk_starts_over() {
        for status in [400, 404, 410] {
            let store = chat_with_a_gap();
            let transport = pages([
                (Some("before=101"), Err(status)),
                (None, answer(101..=150, Some("again=101"))),
                (Some("again=101"), answer(51..=100, Some("again=51"))),
            ]);
            load_older_from(&transport, &store, CHAT).await.unwrap();
            assert!(transport.0.lock().unwrap().is_empty());
            assert_eq!(shown(&store, 120), Vec::from_iter(51..=150));
            let state = store.sync_state(CHAT).unwrap().unwrap();
            assert!(
                state
                    .older_cursor
                    .is_some_and(|link| link.ends_with("again=51"))
            );
        }
    }

    /// A chat with the messages of the minutes 101 to `newest` loaded whose older link is refused,
    /// and `reads` pages of 50 from the newest one on.
    fn refused_after(newest: i64, reads: i64) -> (Store, Pages) {
        let store = Store::open_in_memory().unwrap();
        let ids: Vec<i64> = (101..=newest).rev().collect();
        let page = native_page(&ids, Some("https://teams.live.com/older?before=101"));
        store_newest_page(&store, CHAT, &page, &page_records(CHAT, &page)).unwrap();
        let link =
            |read: i64| -> &'static str { format!("again={}", newest - read * 50 + 1).leak() };
        let mut answers = vec![(Some("before=101"), Err(410))];
        for read in 0..reads {
            let last = newest - read * 50;
            answers.push((
                (read > 0).then(|| link(read)),
                answer(last - 49..=last, Some(link(read + 1))),
            ));
        }
        (store, pages(answers))
    }

    #[tokio::test]
    async fn one_scroll_gets_past_a_long_cache_after_a_refused_link() {
        // 1500 messages are 30 pages, then come the 50 that are missing.
        let (store, transport) = refused_after(1600, 31);
        let written = load_older_from(&transport, &store, CHAT).await.unwrap();
        assert_eq!(written.added.len(), 50);
        assert!(transport.0.lock().unwrap().is_empty());
        assert_eq!(shown(&store, 2000), Vec::from_iter(51..=1600));
    }

    #[tokio::test]
    async fn a_walk_after_a_refused_link_ends_and_the_next_scroll_goes_on() {
        // 60 pages are cached. One read more than allowed would find no answer and panic.
        let (store, transport) = refused_after(3100, MAX_PAGES_AFTER_REFUSAL as i64);
        let written = load_older_from(&transport, &store, CHAT).await.unwrap();
        assert!(written.added.is_empty());
        assert!(transport.0.lock().unwrap().is_empty());
        let state = store.sync_state(CHAT).unwrap().unwrap();
        assert!(state.has_more);
        assert!(
            state
                .older_cursor
                .is_some_and(|link| link.ends_with("again=1101"))
        );
    }

    #[tokio::test]
    async fn a_service_that_refuses_every_link_is_not_asked_endlessly() {
        let store = chat_with_a_gap();
        let transport = pages([
            (Some("before=101"), Err(410)),
            (None, answer(101..=150, Some("again=101"))),
            (Some("again=101"), Err(410)),
        ]);
        assert!(load_older_from(&transport, &store, CHAT).await.is_err());
        assert!(transport.0.lock().unwrap().is_empty());
        assert_eq!(shown(&store, 60), Vec::from_iter(101..=150));
    }

    #[tokio::test]
    async fn a_good_older_link_survives_a_passing_failure() {
        for status in [403, 429, 500] {
            let store = chat_with_a_gap();
            let transport = pages([(Some("before=101"), Err(status))]);
            assert!(load_older_from(&transport, &store, CHAT).await.is_err());
            let state = store.sync_state(CHAT).unwrap().unwrap();
            assert!(
                state
                    .older_cursor
                    .is_some_and(|link| link.ends_with("before=101"))
            );
        }
    }

    #[test]
    fn older_pages_fill_what_a_long_gap_left_out() {
        let store = Store::open_in_memory().unwrap();
        let chat = "19:g@thread.v2";
        let newest = |page: &MessagesPage| {
            store_newest_page(&store, chat, page, &page_records(chat, page)).unwrap()
        };
        let stored = || {
            let messages = store.messages(chat, None, 50).unwrap();
            let mut ids: Vec<i64> = messages
                .iter()
                .map(|message| message.created_at.timestamp_millis())
                .collect();
            ids.sort();
            ids
        };
        let state = || store.sync_state(chat).unwrap().unwrap();
        let first = newest(&native_page(&[2000, 1000], None));
        assert_eq!(first.added.len(), 2);
        assert!(!state().has_more);

        // Long away: the newest page no longer reaches what is stored.
        newest(&native_page(&[8000, 7000], Some("below 7000")));
        assert_eq!(stored(), [1000, 2000, 7000, 8000]);
        assert_eq!(state().older_cursor.as_deref(), Some("below 7000"));

        // Read again unchanged, it writes nothing and paging goes on where it was.
        let again = newest(&native_page(&[8000, 7000], Some("below 7000")));
        assert!(again.added.is_empty() && again.updated.is_empty());

        let page = native_page(&[6000, 5000], Some("below 5000"));
        let written = store_older_page(&store, chat, &page, Some("below 7000")).unwrap();
        assert_eq!(written.added.len(), 2);
        assert!(state().has_more);
        let page = native_page(&[2000, 1000], None);
        let written = store_older_page(&store, chat, &page, Some("below 5000")).unwrap();
        assert!(written.added.is_empty());
        assert_eq!(stored(), [1000, 2000, 5000, 6000, 7000, 8000]);
        assert!(!state().has_more && state().older_cursor.is_none());
    }
}
