//! The real Teams backend: sign-in browser, Teams session, sync engine, realtime socket.
//! Follows `crates/app-state/src/backend.rs` (the GPUI app's supervisor), trimmed to what the
//! GNOME app shows today: chats, channels, messages and notifications.

use std::sync::Arc;
use std::time::Duration;

use chatsvc::{EventKind, MessageEvent, Realtime, RealtimeConfig, RealtimeEvent};
use graph::Graph;
use session::{Session, SessionConfig, Transport};
use store::Store;
use teams_core::{CoreEvent, SyncEngine};
use tokio::sync::{Notify, mpsc, watch};

use super::browser_host::BrowserHost;
use super::{
    Backend, Body, Command, Connection, Event, EventSender, Events, Tasks, emit, incoming_for,
};
use crate::orgs::{Org, Orgs};

type Engine = SyncEngine<Graph>;

const CONNECT_RETRY: Duration = Duration::from_secs(8);
const UNSUPPORTED_RETRY: Duration = Duration::from_secs(60);
const REFRESH_INTERVAL: Duration = Duration::from_secs(120);
const REFRESH_SETTLE: Duration = Duration::from_secs(2);
const REALTIME_RETRY: Duration = Duration::from_secs(15);
const PRESENCE_RESUBSCRIBE: Duration = Duration::from_secs(30 * 60);
const IMAGE_CACHE_MAX_BYTES: u64 = 200 * 1024 * 1024;
const ARRIVAL_RETRY_DELAYS: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(3),
    Duration::from_secs(8),
];
const MAX_ERROR_CHARS: usize = 120;
const ORG_LIST_ATTEMPTS: usize = 5;

/// What outlives a switch of organization: the sign-in browser and the call engine. Calls stay
/// on the home tenant's registration, as in Rusty Teams (`crates/app-state/src/backend.rs`).
#[derive(Clone)]
pub(crate) struct Shared {
    host: BrowserHost,
    transport: Arc<dyn Transport>,
    launcher: Arc<crate::calls::launcher::Launcher>,
    live_retry: Arc<Notify>,
    /// The browser's and the call engine's events, passed on to the open org's channel.
    process: EventSender,
    route: Arc<std::sync::Mutex<EventSender>>,
}

impl Shared {
    /// Closes the browser on quit, so its profile is released for the next start.
    pub(super) async fn stop(&self) {
        self.host.stop().await;
    }
}

/// Opens the cache of `orgs`' active organization and signs in to its tenant.
pub fn start(orgs: &Orgs) -> std::io::Result<(Backend, Events)> {
    // The account selected in `paths::set_account`: its name gives the sign-in browser's ports.
    let account = store::account::process().clone();
    let store = open_store(orgs)?;
    let (events, event_receiver) = async_channel::unbounded();
    let (process, process_receiver) = async_channel::unbounded();
    let route = Arc::new(std::sync::Mutex::new(events.clone()));
    {
        let route = route.clone();
        crate::runtime::spawn(async move {
            while let Ok(event) = process_receiver.recv().await {
                let open = route.lock().ok().map(|sender| sender.clone());
                if let Some(open) = open {
                    let _ = open.send(event).await;
                }
            }
        });
    }
    let live_retry = Arc::new(Notify::new());
    let host = BrowserHost::new(account, process.clone(), live_retry.clone());
    let transport = {
        let _runtime = crate::runtime::runtime().enter();
        host.start(store.clone())
    };
    let launcher = crate::calls::launcher::Launcher::new(
        crate::calls::load_mic(&store),
        crate::calls::load_device(&store, crate::calls::CAMERA_KEY),
    );
    crate::calls::sounds::prefetch();
    let shared = Shared {
        host,
        transport,
        launcher,
        live_retry,
        process,
        route,
    };
    Ok((start_org(shared, store, orgs, events), event_receiver))
}

/// The same account in another organization, as Rusty Teams' restart on it: that tenant's own
/// cache, then a new session, sync engine and live updates for it.
pub(super) fn switch(
    backend: &Backend,
    shared: &Shared,
    orgs: &Orgs,
) -> std::io::Result<(Backend, Events)> {
    let store = open_store(orgs)?;
    backend.tasks.abort_all();
    backend.events.close();
    let (events, receiver) = async_channel::unbounded();
    if let Ok(mut route) = shared.route.lock() {
        *route = events.clone();
    }
    Ok((start_org(shared.clone(), store, orgs, events), receiver))
}

fn open_store(orgs: &Orgs) -> std::io::Result<Arc<Store>> {
    Store::open(&crate::paths::data_dir().join(orgs.database_file()))
        .map(Arc::new)
        .map_err(|error| std::io::Error::other(error.to_string()))
}

fn start_org(shared: Shared, store: Arc<Store>, orgs: &Orgs, events: EventSender) -> Backend {
    let tasks = Tasks::default();
    let (commands, receiver) = mpsc::unbounded_channel();
    let (engine_tx, engine_rx) = watch::channel(None);
    let guest = orgs.active_guest().map(|org| org.id.clone());
    tasks.spawn(supervise(
        store.clone(),
        shared.clone(),
        guest,
        orgs.other_guests(),
        events.clone(),
        engine_tx,
        tasks.clone(),
    ));
    tasks.spawn(handle_commands(
        receiver,
        engine_rx.clone(),
        shared.host.clone(),
        events.clone(),
    ));
    Backend {
        store,
        commands,
        demo: false,
        calls: crate::calls::Calls::Live(shared.launcher.clone()),
        live: Some(shared),
        engine: Some(engine_rx),
        demo_folder: None,
        events,
        tasks,
    }
}

pub(super) fn shorten(text: &str) -> String {
    text.chars().take(MAX_ERROR_CHARS).collect()
}

fn connection_for(error: &session::Error) -> Connection {
    let consumer = session::is_consumer_token_refused(&error.to_string());
    match error {
        _ if consumer => Connection::UnsupportedAccount,
        session::Error::NoBrowser { reason, .. } => Connection::NoBrowser(shorten(reason)),
        session::Error::LoginRequired(_) | session::Error::NoFreshToken { .. } => {
            Connection::SignIn
        }
        other => Connection::Offline(shorten(&other.to_string())),
    }
}

fn connection_for_core(error: &teams_core::Error) -> Connection {
    match error {
        teams_core::Error::Graph(graph::Error::Session(inner)) => connection_for(inner),
        other => Connection::Offline(shorten(&other.to_string())),
    }
}

fn retry_after(connection: &Connection) -> Duration {
    match connection {
        Connection::UnsupportedAccount => UNSUPPORTED_RETRY,
        _ => CONNECT_RETRY,
    }
}

/// `guest`: the open guest org's tenant id; `None` is the home tenant.
async fn supervise(
    store: Arc<Store>,
    shared: Shared,
    guest: Option<String>,
    stale_guest_logins: Vec<String>,
    events: EventSender,
    engine_tx: watch::Sender<Option<Arc<Engine>>>,
    tasks: Tasks,
) {
    emit(&events, Event::Connection(Connection::Connecting));
    let home = loop {
        match Session::with_transport(shared.transport.clone(), SessionConfig::for_app()).await {
            Ok(session) => break session,
            Err(error) => {
                log::info!("Teams session not ready: {error}");
                let connection = connection_for(&error);
                let wait = retry_after(&connection);
                emit(&events, Event::Connection(connection));
                tokio::time::sleep(wait).await;
            }
        }
    };
    // The browser runs now: a guest org's sign-in page left open (e.g. after leaving that org)
    // goes, as in Rusty Teams.
    shared.host.close_tenant_login_tabs(stale_guest_logins);
    tasks.spawn(org_list(
        home.clone(),
        guest.clone(),
        events.clone(),
        tasks.clone(),
    ));
    tasks.spawn(msal_key_loop(home.clone()));
    // Signed in: register for calls, so this device rings too (once, on the home tenant).
    shared
        .launcher
        .begin(shared.transport.clone(), shared.process.clone());
    // Chat files of a guest org go to the home OneDrive: the guest tenant has none.
    let (session, home_drive) = match &guest {
        Some(tenant) => (home.in_tenant(tenant), Some(home.clone())),
        None => (home.clone(), None),
    };
    let build = || {
        let graph = Graph::new(session.clone());
        let graph = match &home_drive {
            Some(home) => graph.with_home_drive(home.clone()),
            None => graph,
        };
        SyncEngine::new(graph, store.clone())
    };
    // Pictures in messages are kept as files, as Rusty Teams does, so the views can load them.
    let engine = build()
        .with_image_dir(
            &crate::paths::data_dir().join("images"),
            IMAGE_CACHE_MAX_BYTES,
        )
        .unwrap_or_else(|error| {
            log::warn!("image folder not usable: {error}");
            build()
        });
    let engine = Arc::new(engine);
    let _ = engine_tx.send(Some(engine.clone()));
    tasks.spawn(forward_core_events(engine.clone(), events.clone()));
    let own_status = engine.clone();
    tokio::spawn(async move {
        if let Err(error) = own_status.refresh_own_status().await {
            log::debug!("own status not loaded: {error}");
        }
    });
    tasks.spawn(presence_resubscribe_loop(engine.clone()));
    let (nudge, nudges) = mpsc::unbounded_channel();
    tasks.spawn(realtime_loop(
        session,
        engine.clone(),
        events.clone(),
        nudge,
        shared.live_retry.clone(),
    ));
    refresh_loop(engine, events, nudges).await;
}

/// Reads the account's organizations once per start, retried a few times while sign-in settles,
/// and keeps every org that is not open live for its unread count and sign-in sign
/// (Rusty Teams' `org_list`).
async fn org_list(home: Session, open_guest: Option<String>, events: EventSender, tasks: Tasks) {
    for _ in 0..ORG_LIST_ATTEMPTS {
        match chatsvc::list_tenants(&home).await {
            Ok(tenants) => {
                // The home tenant is listed first (chatsvc sorts guests last).
                let home_id = tenants
                    .iter()
                    .find(|tenant| !tenant.guest)
                    .map(|tenant| tenant.id.clone());
                let mut orgs = Vec::with_capacity(tenants.len());
                for tenant in tenants {
                    let org = Org {
                        id: tenant.id,
                        name: tenant.name,
                        guest: tenant.guest,
                    };
                    let open = match &open_guest {
                        Some(open) => open.eq_ignore_ascii_case(&org.id),
                        None => home_id.as_deref() == Some(org.id.as_str()),
                    };
                    if !open {
                        let session = if org.guest {
                            home.in_tenant(&org.id)
                        } else {
                            home.clone()
                        };
                        tasks.spawn(super::org_watch::watch(
                            session,
                            org.id.clone(),
                            tenant.user_id,
                            events.clone(),
                        ));
                    }
                    orgs.push(org);
                }
                emit(&events, Event::Orgs(orgs));
                return;
            }
            Err(error) => {
                log::info!("organizations not loaded: {error}");
                tokio::time::sleep(CONNECT_RETRY).await;
            }
        }
    }
}

/// Gives the MSAL cache key an expiry once the page is signed in, so the next start can read the
/// token cache without a new sign-in.
async fn msal_key_loop(session: Session) {
    if !session.can_persist_msal_key() {
        return;
    }
    let mut wait = Duration::from_secs(5);
    loop {
        tokio::time::sleep(wait).await;
        match tokio::time::timeout(Duration::from_secs(10), session.persist_msal_key()).await {
            Ok(Ok(true)) => return,
            Ok(Ok(false)) => {}
            Ok(Err(error)) => log::debug!("MSAL key not persisted yet: {error}"),
            Err(_) => log::debug!("MSAL key persistence timed out"),
        }
        wait = (wait * 2).min(Duration::from_secs(300));
    }
}

async fn forward_core_events(engine: Arc<Engine>, events: EventSender) {
    let mut receiver = engine.subscribe();
    loop {
        let event = match receiver.recv().await {
            Ok(event) => event,
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => CoreEvent::SidebarChanged,
            Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
        };
        let forwarded = match event {
            CoreEvent::SidebarChanged | CoreEvent::FoldersChanged => Some(Event::SidebarChanged),
            CoreEvent::MessagesChanged { conversation_id }
            | CoreEvent::MessagesStoredLate {
                conversation_id, ..
            } => Some(Event::MessagesChanged(conversation_id)),
            CoreEvent::AvatarsChanged { .. } => Some(Event::AvatarsChanged),
            CoreEvent::PresenceStatusChanged(status) => Some(Event::OwnStatus(status)),
            CoreEvent::PresenceChanged => Some(Event::PresenceChanged),
            CoreEvent::ActivityChanged => Some(Event::ActivityChanged),
            CoreEvent::Error { message } => {
                log::warn!("sync: {message}");
                None
            }
            _ => None,
        };
        if let Some(event) = forwarded
            && events.send(event).await.is_err()
        {
            return;
        }
    }
}

/// Teams forgets presence subscriptions after a while; Rusty Teams renews them every half hour.
async fn presence_resubscribe_loop(engine: Arc<Engine>) {
    let mut interval = tokio::time::interval(PRESENCE_RESUBSCRIBE);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    interval.tick().await;
    loop {
        interval.tick().await;
        if let Err(error) = engine.resubscribe_presence().await {
            log::debug!("presence not resubscribed: {error}");
        }
    }
}

/// Follows and reads presence, then caches it so the next start shows it at once.
async fn watch_presence(engine: &Engine, user_ids: Vec<String>) {
    if let Err(error) = engine.watch_presence(&user_ids).await {
        log::debug!("presence not followed: {error}");
    }
    if let Err(error) = engine.refresh_presence(&user_ids).await {
        log::debug!("presence not read: {error}");
        return;
    }
    let rows: Vec<(String, String)> = user_ids
        .iter()
        .filter_map(|user_id| {
            let presence = engine.presence(user_id)?;
            let code = crate::status::shown_of(&presence).code();
            Some((user_id.clone(), code.to_owned()))
        })
        .collect();
    if !rows.is_empty() {
        let _ = engine.store().upsert_presences(&rows, chrono::Utc::now());
    }
}

async fn refresh_loop(
    engine: Arc<Engine>,
    events: EventSender,
    mut nudges: mpsc::UnboundedReceiver<()>,
) {
    let mut interval = tokio::time::interval(REFRESH_INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = interval.tick() => {}
            nudge = nudges.recv() => {
                if nudge.is_none() {
                    return;
                }
                tokio::time::sleep(REFRESH_SETTLE).await;
                while nudges.try_recv().is_ok() {}
            }
        }
        match engine.refresh_sidebar().await {
            Ok(_) => {
                emit(&events, Event::Connection(Connection::Online));
                emit(&events, Event::SidebarChanged);
                if let Err(error) = engine.refresh_folders().await {
                    log::debug!("chat folders not refreshed: {error}");
                }
            }
            Err(error) => {
                log::warn!("sidebar refresh failed: {error}");
                let connection = connection_for_core(&error);
                let wait = retry_after(&connection);
                emit(&events, Event::Connection(connection));
                tokio::time::sleep(wait).await;
            }
        }
    }
}

async fn realtime_loop(
    session: Session,
    engine: Arc<Engine>,
    events: EventSender,
    nudge: mpsc::UnboundedSender<()>,
    live_retry: Arc<Notify>,
) {
    loop {
        let config = RealtimeConfig {
            initially_active: true,
            retry: Some(live_retry.clone()),
            ..RealtimeConfig::default()
        };
        match Realtime::start_with(&session, config).await {
            Ok(mut realtime) => {
                log::info!("live updates connected");
                let _ = nudge.send(());
                // The feed is read once connected, then again on each push to it.
                let activity = engine.clone();
                tokio::spawn(async move { activity.refresh_activity().await });
                while let Some(event) = realtime.recv().await {
                    match event {
                        RealtimeEvent::Message(message) => {
                            if message.conversation_id.as_deref() == Some(chatsvc::ACTIVITY_FEED_ID)
                            {
                                let activity = engine.clone();
                                tokio::spawn(async move { activity.refresh_activity().await });
                            }
                            let receipts = engine.clone();
                            let receipt_event = message.clone();
                            tokio::spawn(async move {
                                receipts.handle_receipt_event(&receipt_event).await
                            });
                            tokio::spawn(handle_message_event(
                                engine.clone(),
                                nudge.clone(),
                                events.clone(),
                                message,
                            ));
                        }
                        RealtimeEvent::Presence(updates) => {
                            engine.apply_presence(&updates);
                            // Set in another Teams client: show it here too.
                            if engine.concerns_me(&updates) {
                                let engine = engine.clone();
                                tokio::spawn(async move { engine.refresh_own_status().await });
                            }
                        }
                        RealtimeEvent::Endpoint(endpoint) => {
                            let engine = engine.clone();
                            tokio::spawn(async move { engine.presence_endpoint(endpoint).await });
                        }
                        RealtimeEvent::Status(status) => {
                            let receipts = engine.clone();
                            tokio::spawn(
                                async move { receipts.handle_receipt_status(&status).await },
                            );
                        }
                        RealtimeEvent::Typing(typing) => {
                            // `8:orgid:<id>`: the id, as the store keeps people.
                            let user_id = typing
                                .user_id
                                .rsplit(':')
                                .next()
                                .unwrap_or_default()
                                .to_owned();
                            emit(
                                &events,
                                Event::Typing {
                                    conversation_id: typing.conversation_id,
                                    user_id,
                                    name: typing.display_name,
                                    active: typing.active,
                                },
                            );
                        }
                    }
                }
                log::info!("live updates disconnected, reconnecting");
            }
            Err(error) => {
                log::warn!("live updates did not start: {error}");
                if session::is_consumer_token_refused(&error.to_string()) {
                    emit(&events, Event::Connection(Connection::UnsupportedAccount));
                }
            }
        }
        tokio::select! {
            _ = tokio::time::sleep(REALTIME_RETRY) => {}
            _ = live_retry.notified() => {}
        }
    }
}

/// New or changed message: fetch it into the cache; a new one from someone else may notify.
async fn handle_message_event(
    engine: Arc<Engine>,
    nudge: mpsc::UnboundedSender<()>,
    events: EventSender,
    event: MessageEvent,
) {
    let Some(conversation_id) = event.conversation_id.clone() else {
        return;
    };
    let outcome = match (event.kind, event.message_id.clone()) {
        (EventKind::MessageUpdate, Some(message_id)) => engine
            .refresh_message(&conversation_id, &message_id)
            .await
            .map(|_| ()),
        (EventKind::MessageUpdate | EventKind::NewMessage, _) => {
            engine.fetch_newer(&conversation_id).await.map(|_| ())
        }
        _ => return,
    };
    let unknown = matches!(outcome, Err(teams_core::Error::UnknownConversation(_)));
    if unknown || event.kind == EventKind::NewMessage {
        let _ = nudge.send(());
    }
    if outcome.is_err() || event.kind != EventKind::NewMessage {
        return;
    }
    let Some(message_id) = event.message_id else {
        return;
    };
    let _ = engine
        .fetch_until_cached(&conversation_id, &message_id, &ARRIVAL_RETRY_DELAYS)
        .await;
    let store = engine.store();
    let Ok(records) = store.messages_by_id(&conversation_id, std::slice::from_ref(&message_id))
    else {
        return;
    };
    let me = engine.me().map(|me| me.user_id);
    if let Some(record) = records.get(&message_id)
        && let Some(incoming) = incoming_for(store, record, me.as_deref())
    {
        emit(&events, Event::Incoming(incoming));
    }
}

/// UI commands. `ShowSignIn` works at once; the others wait until the session is up.
async fn handle_commands(
    mut commands: mpsc::UnboundedReceiver<Command>,
    engine_rx: watch::Receiver<Option<Arc<Engine>>>,
    host: BrowserHost,
    events: EventSender,
) {
    while let Some(command) = commands.recv().await {
        if let Command::ShowSignIn = command {
            host.show_sign_in();
            continue;
        }
        let engine = engine_rx.borrow().clone();
        if let Some(engine) = engine {
            let events = events.clone();
            tokio::spawn(async move { run_command(&engine, &events, command).await });
            continue;
        }
        // Without a session nothing that reaches other people waits unseen: a message comes
        // back, a reaction, edit or delete says it failed, typing is dropped. The rest (opening,
        // reading, status) waits for the session, each on its own so nothing queues behind it.
        match command {
            Command::Send {
                conversation_id,
                body,
                files,
                ..
            }
            | Command::Post {
                channel_id: conversation_id,
                body,
                files,
            } => emit(
                &events,
                Event::SendFailed {
                    conversation_id,
                    body,
                    files,
                    error: NOT_CONNECTED.to_owned(),
                },
            ),
            Command::NewChat { body, .. } => emit(
                &events,
                Event::NewChatFailed {
                    body,
                    error: NOT_CONNECTED.to_owned(),
                },
            ),
            Command::React { .. } | Command::Edit { .. } | Command::Delete { .. } => {
                emit(&events, Event::Failed(format!("Not done: {NOT_CONNECTED}")))
            }
            Command::Typing { .. } => {}
            command => {
                let (mut engine_rx, events) = (engine_rx.clone(), events.clone());
                tokio::spawn(async move {
                    let engine = match engine_rx.wait_for(Option::is_some).await {
                        Ok(engine) => engine.clone().expect("engine is set"),
                        Err(_) => return,
                    };
                    run_command(&engine, &events, command).await;
                });
            }
        }
    }
}

const NOT_CONNECTED: &str = "not connected to Teams yet";

async fn run_command(engine: &Engine, events: &EventSender, command: Command) {
    match command {
        Command::Open(id) => {
            if let Err(error) = engine.fetch_newer(&id).await {
                log::warn!("conversation not refreshed: {error}");
            }
        }
        Command::LoadOlder(id) => {
            if let Err(error) = engine.load_older(&id).await {
                log::warn!("older messages not loaded: {error}");
            }
        }
        Command::Send {
            conversation_id,
            body,
            thread_root_id,
            quote_id,
            files,
        } => {
            let sent = send(
                engine,
                events,
                &conversation_id,
                &body,
                Placement::from(thread_root_id.as_deref(), quote_id.as_deref()),
                &files,
            )
            .await;
            if let Err(error) = sent {
                log::warn!("message not sent: {error}");
                emit(
                    events,
                    Event::SendFailed {
                        conversation_id,
                        body,
                        files,
                        error: shorten(&error.to_string()),
                    },
                );
            }
        }
        Command::Post {
            channel_id,
            body,
            files,
        } => {
            let posted = send(engine, events, &channel_id, &body, Placement::Post, &files).await;
            if let Err(error) = posted {
                log::warn!("post not sent: {error}");
                emit(
                    events,
                    Event::SendFailed {
                        conversation_id: channel_id,
                        body,
                        files,
                        error: shorten(&error),
                    },
                );
            }
        }
        Command::MarkRead(id) => {
            if let Err(error) = engine.mark_read(&id).await {
                log::debug!("not marked read: {error}");
            }
        }
        Command::MarkActivityRead(id) => {
            if let Err(error) = engine.mark_activity_read(&id).await {
                log::debug!("activity not marked read: {error}");
            }
        }
        Command::MarkAllActivityRead => {
            if let Err(error) = engine.mark_all_activity_read().await {
                log::debug!("activity not marked read: {error}");
            }
        }
        Command::FetchAvatars(user_ids) => {
            if let Err(error) = engine.fetch_avatars(&user_ids).await {
                log::debug!("avatars not fetched: {error}");
            }
        }
        Command::ShowSignIn => {}
        Command::SetAvailability(forced) => {
            if let Err(error) = engine.set_own_availability(forced).await {
                log::warn!("status not set: {error}");
                emit(events, Event::StatusFailed("Status"));
                let _ = engine.refresh_own_status().await;
            }
        }
        Command::SetStatusNote(note) => {
            if let Err(error) = engine.set_own_status_note(note).await {
                log::warn!("status message not set: {error}");
                emit(events, Event::StatusFailed("Status message"));
                let _ = engine.refresh_own_status().await;
            }
        }
        Command::WatchPresence(user_ids) => watch_presence(engine, user_ids).await,
        Command::React {
            conversation_id,
            message_id,
            reaction,
            on,
        } => {
            let done = if on {
                engine
                    .set_reaction(&conversation_id, &message_id, &reaction)
                    .await
            } else {
                engine
                    .unset_reaction(&conversation_id, &message_id, &reaction)
                    .await
            };
            if let Err(error) = done {
                log::warn!("reaction not sent: {error}");
                emit(events, Event::Failed(REACTION_FAILED.to_owned()));
            }
        }
        Command::Edit {
            conversation_id,
            message_id,
            body,
        } => {
            if let Err(error) = engine
                .edit_message_html(&conversation_id, &message_id, &body.html, &body.mentions)
                .await
            {
                log::warn!("message not edited: {error}");
                emit(events, Event::Failed(EDIT_FAILED.to_owned()));
            }
        }
        Command::Delete {
            conversation_id,
            message_id,
            undo,
        } => {
            let done = if undo {
                engine
                    .undo_soft_delete_message(&conversation_id, &message_id)
                    .await
            } else {
                engine
                    .soft_delete_message(&conversation_id, &message_id)
                    .await
            };
            if let Err(error) = done {
                log::warn!("delete not done: {error}");
                let text = if undo { RESTORE_FAILED } else { DELETE_FAILED };
                emit(events, Event::Failed(text.to_owned()));
            }
        }
        Command::Typing {
            conversation_id,
            thread_root_id,
        } => {
            if let Err(error) = engine
                .send_typing(&conversation_id, thread_root_id.as_deref(), true)
                .await
            {
                log::debug!("typing not sent: {error}");
            }
        }
        Command::NewChat {
            people,
            topic,
            body,
        } => {
            let created = match people.as_slice() {
                [one] => engine.create_one_on_one(one).await,
                _ => engine.create_group(&people, topic.as_deref()).await,
            };
            let chat_id = match created {
                Ok(chat_id) => chat_id,
                Err(error) => {
                    log::warn!("chat not created: {error}");
                    emit(
                        events,
                        Event::NewChatFailed {
                            body,
                            error: shorten(&error.to_string()),
                        },
                    );
                    return;
                }
            };
            emit(events, Event::SidebarChanged);
            emit(events, Event::ChatCreated(chat_id.clone()));
            if let Err(error) = engine
                .send_message_with_extras(
                    &chat_id,
                    &body.html,
                    None,
                    &body.mentions,
                    &teams_core::MessageExtras::default(),
                )
                .await
            {
                log::warn!("first message not sent: {error}");
                emit(
                    events,
                    Event::SendFailed {
                        conversation_id: chat_id,
                        body,
                        files: Vec::new(),
                        error: shorten(&error.to_string()),
                    },
                );
            }
        }
    }
}

const REACTION_FAILED: &str = "Could not send the reaction";
const EDIT_FAILED: &str = "Could not edit the message";
const DELETE_FAILED: &str = "Could not delete the message";
const RESTORE_FAILED: &str = "Could not restore the message";

/// Where a message goes.
enum Placement<'a> {
    /// A chat message, or a channel reply in that post's thread.
    Message { thread_root_id: Option<&'a str> },
    /// A chat reply quoting that message.
    Quote(&'a str),
    /// A new channel post.
    Post,
}

impl<'a> Placement<'a> {
    fn from(thread_root_id: Option<&'a str>, quote_id: Option<&'a str>) -> Self {
        match quote_id {
            Some(quote_id) => Placement::Quote(quote_id),
            None => Placement::Message { thread_root_id },
        }
    }
}

/// Sends a message with its files uploaded first. When it fails after an upload, the uploads
/// are removed again, so nothing stays shared with the chat or the channel that was not sent.
async fn send(
    engine: &Engine,
    events: &EventSender,
    conversation_id: &str,
    body: &Body,
    placement: Placement<'_>,
    files: &[std::path::PathBuf],
) -> Result<(), String> {
    let mut uploads = Vec::new();
    let sent = send_uploading(
        engine,
        events,
        conversation_id,
        body,
        placement,
        files,
        &mut uploads,
    )
    .await;
    if sent.is_err() {
        for uploaded in &uploads {
            if let Err(error) = engine.discard_attachment(uploaded).await {
                log::warn!("upload not removed after a failed send: {error}");
            }
        }
    }
    sent
}

async fn send_uploading(
    engine: &Engine,
    events: &EventSender,
    conversation_id: &str,
    body: &Body,
    placement: Placement<'_>,
    files: &[std::path::PathBuf],
    uploads: &mut Vec<teams_core::UploadedFile>,
) -> Result<(), String> {
    let mut extras = teams_core::MessageExtras::default();
    for path in files {
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "file".to_owned());
        let failed = |error: &dyn std::fmt::Display| format!("{name}: {error}");
        let bytes = tokio::fs::read(path)
            .await
            .map_err(|error| failed(&error))?;
        let uploaded = engine
            .upload_attachment_file(conversation_id, &name, &bytes, {
                let (events, conversation_id, file) =
                    (events.clone(), conversation_id.to_owned(), name.clone());
                move |percent| {
                    let _ = events.try_send(Event::UploadProgress {
                        conversation_id: conversation_id.clone(),
                        file: file.clone(),
                        percent,
                    });
                }
            })
            .await
            .map_err(|error| failed(&error))?;
        uploads.push(uploaded.clone());
        // As teams-core's upload_attachment: shared read-only with the chat, by its link.
        let link = engine
            .share_attachment(conversation_id, &uploaded)
            .await
            .map_err(|error| failed(&error))?;
        let mut reference = uploaded
            .reference()
            .ok_or_else(|| failed(&"the upload has no id"))?;
        if let Some(link) = link.filter(|link| !link.is_empty()) {
            reference.content_url = link;
        }
        extras.files.push(reference);
    }
    // Files alone go without text, as Teams sends them.
    let html = if body.is_empty() {
        String::new()
    } else {
        body.html.clone()
    };
    let mentions = &body.mentions;
    let sent = match placement {
        Placement::Quote(quote_id) => {
            engine
                .reply_to_with_extras(conversation_id, quote_id, &html, mentions, &extras)
                .await
        }
        Placement::Message { thread_root_id } => {
            engine
                .send_message_with_extras(conversation_id, &html, thread_root_id, mentions, &extras)
                .await
        }
        Placement::Post => {
            engine
                .post_to_channel_with_extras(conversation_id, &html, None, mentions, &extras)
                .await
        }
    };
    sent.map(|_| ()).map_err(|error| error.to_string())
}
