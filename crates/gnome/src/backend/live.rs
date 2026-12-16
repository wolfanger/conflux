//! The real Teams backend: sign-in browser, Teams session, sync engine, realtime socket.
//! Follows `crates/app-state/src/backend.rs` (the GPUI app's supervisor), trimmed to what the
//! GNOME app shows today: chats, channels, messages and notifications.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use chatsvc::{EventKind, MessageEvent, Realtime, RealtimeConfig, RealtimeEvent, StatusKind};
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
/// How often the chat list and the folders are read again while live updates are off or
/// failing, and how soon a failed read is tried again.
const REFRESH_INTERVAL: Duration = Duration::from_secs(120);
/// The same while live updates arrive (Rusty Teams since b033db8a): pushes carry new messages,
/// and a reconnect resyncs at once, so this only catches what Teams never pushes.
const LIVE_REFRESH_INTERVAL: Duration = Duration::from_secs(10 * 60);
/// The chat list alone while live updates arrive: no push carries a read done on another
/// device, so this clears its unread mark.
const LIVE_CHATS_INTERVAL: Duration = Duration::from_secs(3 * 60);
/// How often the sync loop checks which read is due.
const SYNC_TICK: Duration = Duration::from_secs(60);
/// Between two chats whose list line is looked up after a sync.
const LINE_FILL_PAUSE: Duration = Duration::from_millis(500);
const REFRESH_SETTLE: Duration = Duration::from_secs(2);
const REALTIME_RETRY: Duration = Duration::from_secs(15);
/// Failed starts in a row double the wait up to this; each start looks up a token in the tab.
const REALTIME_RETRY_MAX: Duration = Duration::from_secs(5 * 60);
/// A start counts as working once it stayed up this long, or once something arrived on it.
const REALTIME_PROVEN_AFTER: Duration = Duration::from_secs(60);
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
    /// A finished sign-in: the open org reconnects everything at once.
    reconnect: Arc<Notify>,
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
    let reconnect = Arc::new(Notify::new());
    let host = BrowserHost::new(account, process.clone(), reconnect.clone());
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
        reconnect,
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
    let folder = crate::paths::data_dir();
    let open = |file: &str| {
        Store::open(&folder.join(file))
            .map(Arc::new)
            .map_err(|error| std::io::Error::other(error.to_string()))
    };
    let store = open(&orgs.database_file())?;
    // As Rusty Teams (`Store::take_app_settings_from`): a guest org's cache keeps its chats, the
    // app's settings (devices, microphone, join choices) stay in the home org's cache.
    if orgs.active_guest().is_some() {
        store.take_app_settings_from(open(crate::orgs::HOME_DATABASE)?);
    }
    Ok(store)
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
    let network_back = Arc::new(Notify::new());
    // Live updates arrive: the chat list and folders are read less often.
    let live = Arc::new(AtomicBool::new(false));
    tasks.spawn(reconnect_loop(
        shared.reconnect.clone(),
        [home.clone(), session.clone()],
        shared.launcher.clone(),
        nudge.clone(),
        shared.live_retry.clone(),
    ));
    tasks.spawn(realtime_loop(
        session,
        engine.clone(),
        events.clone(),
        nudge,
        shared.live_retry.clone(),
        network_back.clone(),
        live.clone(),
    ));
    refresh_loop(engine, events, nudges, network_back, live).await;
}

/// A finished sign-in reconnects at once, as Rusty Teams' `reconnect_loop` (97e1a70c): token
/// waits may start again (Microsoft refused them while the sign-in page showed), the chat list
/// and folders are read now (pushes may have been missed) and live updates connect again.
async fn reconnect_loop(
    reconnect: Arc<Notify>,
    sessions: [Session; 2],
    launcher: Arc<crate::calls::launcher::Launcher>,
    nudge: mpsc::UnboundedSender<Resync>,
    live_retry: Arc<Notify>,
) {
    loop {
        reconnect.notified().await;
        for session in &sessions {
            session.end_token_cooldowns();
        }
        launcher.end_token_cooldowns();
        if nudge.send(Resync::Full).is_err() {
            return;
        }
        live_retry.notify_one();
    }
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

/// What a nudge to the sync loop asks for (Rusty Teams' `Resync`). Nudges that arrive together
/// are merged into the larger one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Resync {
    /// The chat list: unread marks, new chats, renames.
    Chats,
    /// The chat list and the folders, as on the interval: pushes may have been missed.
    Full,
}

/// When the chat list and the folders are read, Rusty Teams' `SyncClock` (b033db8a).
#[derive(Debug, Default)]
struct SyncClock {
    /// The last full read that worked. Cleared by a failed one, so it is tried again.
    full_ok: Option<Instant>,
    /// The last full read started, worked or not.
    full_tried: Option<Instant>,
    /// The last chat list read that worked, alone or as part of a full read.
    chats_ok: Option<Instant>,
    /// The last chat list read started, worked or not.
    chats_tried: Option<Instant>,
}

impl SyncClock {
    /// While live updates are off or failing, a full read every [`REFRESH_INTERVAL`]. While live,
    /// a full read every [`LIVE_REFRESH_INTERVAL`] and the chat list every [`LIVE_CHATS_INTERVAL`].
    /// A failed read is tried again after [`REFRESH_INTERVAL`] either way.
    fn due(&self, live: bool, now: Instant) -> Option<Resync> {
        // Reads start a moment after their tick, so the next tick comes a little short of them.
        const SLACK: Duration = Duration::from_secs(5);
        let due = |at: Option<Instant>, every: Duration| {
            at.is_none_or(|at| now.saturating_duration_since(at) + SLACK >= every)
        };
        let full = due(self.full_tried, REFRESH_INTERVAL)
            && (!live || due(self.full_ok, LIVE_REFRESH_INTERVAL));
        if full {
            Some(Resync::Full)
        } else if live
            && due(self.chats_ok, LIVE_CHATS_INTERVAL)
            && due(self.chats_tried, REFRESH_INTERVAL)
        {
            Some(Resync::Chats)
        } else {
            None
        }
    }

    fn record(&mut self, resync: Resync, started: Instant, chats_ok: bool, folders_ok: bool) {
        self.chats_tried = Some(started);
        if chats_ok {
            self.chats_ok = Some(started);
        }
        if resync == Resync::Full {
            self.full_tried = Some(started);
            self.full_ok = (chats_ok && folders_ok).then_some(started);
        }
    }
}

/// `network_back`: a read that works after failing wakes a live start waiting out its backoff.
/// `live`: live updates arrive, so reads are rarer.
async fn refresh_loop(
    engine: Arc<Engine>,
    events: EventSender,
    mut nudges: mpsc::UnboundedReceiver<Resync>,
    network_back: Arc<Notify>,
    live: Arc<AtomicBool>,
) {
    let mut sync_failing = false;
    let mut clock = SyncClock::default();
    let mut interval = tokio::time::interval(SYNC_TICK);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        let resync = tokio::select! {
            _ = interval.tick() => {
                let Some(resync) = clock.due(live.load(Ordering::SeqCst), Instant::now()) else {
                    continue;
                };
                resync
            }
            nudge = nudges.recv() => {
                let Some(mut resync) = nudge else {
                    return;
                };
                tokio::time::sleep(REFRESH_SETTLE).await;
                while let Ok(more) = nudges.try_recv() {
                    resync = resync.max(more);
                }
                resync
            }
        };
        let started = Instant::now();
        match engine.refresh_sidebar().await {
            Ok(_) => {
                if std::mem::take(&mut sync_failing) {
                    network_back.notify_waiters();
                }
                emit(&events, Event::Connection(Connection::Online));
                emit(&events, Event::SidebarChanged);
                // Listed chats get their line without being opened (Rusty Teams' 7242543c);
                // stops once this org's window is gone.
                let (line_engine, line_events) = (engine.clone(), events.clone());
                tokio::spawn(async move {
                    line_engine
                        .fill_unknown_lines(LINE_FILL_PAUSE, || !line_events.is_closed())
                        .await
                });
                if resync == Resync::Chats {
                    clock.record(resync, started, true, false);
                    continue;
                }
                let folders = engine.refresh_folders().await;
                clock.record(resync, started, true, folders.is_ok());
                if let Err(error) = folders {
                    log::debug!("chat folders not refreshed: {error}");
                }
            }
            Err(error) => {
                clock.record(resync, started, false, false);
                sync_failing = true;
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
    nudge: mpsc::UnboundedSender<Resync>,
    live_retry: Arc<Notify>,
    network_back: Arc<Notify>,
    live: Arc<AtomicBool>,
) {
    // Failed starts back off, as Rusty Teams' since 85bd0e43.
    let mut failed_starts = 0u32;
    loop {
        let config = RealtimeConfig {
            initially_active: true,
            retry: Some(live_retry.clone()),
            ..RealtimeConfig::default()
        };
        let (start, woke) =
            super::live_backoff::noticing_resume(Realtime::start_with(&session, config)).await;
        if woke {
            failed_starts = 0;
        }
        match start {
            Ok(mut realtime) => {
                log::info!("live updates connected");
                let started = tokio::time::Instant::now();
                let mut proven = false;
                // Each start reads everything again; inside it, pushes missed since a drop.
                let _ = nudge.send(Resync::Full);
                let mut gap = false;
                // The feed is read once connected, then again on each push to it.
                let activity = engine.clone();
                tokio::spawn(async move { activity.refresh_activity().await });
                while let Some(event) = realtime.recv().await {
                    if !proven && proves_live(&event) {
                        proven = true;
                        failed_starts = 0;
                    }
                    match &event {
                        RealtimeEvent::Message(_) => live.store(true, Ordering::SeqCst),
                        RealtimeEvent::Status(status) => {
                            live.store(
                                live_after(status.kind, live.load(Ordering::SeqCst)),
                                Ordering::SeqCst,
                            );
                            if let Some(resync) = resync_after(status.kind, &mut gap) {
                                let _ = nudge.send(resync);
                            }
                        }
                        _ => {}
                    }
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
                live.store(false, Ordering::SeqCst);
                // A start that drops before it worked counts as a failed one, or it would loop
                // at the base wait.
                if start_worked(proven, started.elapsed()) {
                    failed_starts = 0;
                } else {
                    failed_starts = failed_starts.saturating_add(1);
                }
                log::info!(
                    "live updates disconnected, reconnecting in {} s",
                    realtime_retry(failed_starts).as_secs()
                );
            }
            Err(error) => {
                live.store(false, Ordering::SeqCst);
                failed_starts = failures_after_error(failed_starts, awaits_sign_in(&error));
                log::warn!(
                    "live updates did not start (try {failed_starts}, next in {} s): {error}",
                    realtime_retry(failed_starts).as_secs()
                );
                if session::is_consumer_token_refused(&error.to_string()) {
                    emit(&events, Event::Connection(Connection::UnsupportedAccount));
                }
            }
        }
        let wait = super::live_backoff::jittered(realtime_retry(failed_starts));
        tokio::select! {
            resumed = super::live_backoff::sleep_noticing_resume(wait) => {
                if resumed {
                    failed_starts = 0;
                }
            }
            // A finished sign-in, or a sync that works again after failing: the network is back.
            _ = live_retry.notified() => failed_starts = 0,
            _ = network_back.notified() => failed_starts = 0,
        }
    }
}

/// Whether pushes arrive after this status (Rusty Teams' `live_after`).
fn live_after(kind: StatusKind, live: bool) -> bool {
    match kind {
        StatusKind::Connected => true,
        // An error can mean pushes stopped while the socket stays up (a failed registration), so
        // fall back to the 120 s cadence until the next connect.
        StatusKind::Disconnected | StatusKind::Error => false,
        StatusKind::MessageLoss => live,
    }
}

/// The read a status inside one live start asks for (Rusty Teams' `LiveGap`, cc22327d): all of
/// it after a connect that follows a drop (`gap`), or after a message loss. The start itself
/// already read everything, so its first connect asks for nothing.
fn resync_after(kind: StatusKind, gap: &mut bool) -> Option<Resync> {
    match kind {
        StatusKind::Connected => std::mem::take(gap).then_some(Resync::Full),
        StatusKind::MessageLoss => Some(Resync::Full),
        StatusKind::Disconnected | StatusKind::Error => {
            *gap = true;
            None
        }
    }
}

/// Anything but a status that is not Connected shows the connection carries pushes.
fn proves_live(event: &RealtimeEvent) -> bool {
    match event {
        RealtimeEvent::Status(status) => status.kind == StatusKind::Connected,
        _ => true,
    }
}

fn start_worked(proven: bool, up_for: Duration) -> bool {
    proven || up_for >= REALTIME_PROVEN_AFTER
}

/// The session was refused, or its tab shows the sign-in page after that: a finished sign-in
/// brings live updates back (`reconnect_loop`), so the wait stays short.
fn awaits_sign_in(error: &chatsvc::Error) -> bool {
    matches!(
        error,
        chatsvc::Error::Session(inner)
            if inner.refresh_refused() || matches!(inner, session::Error::LoginRequired(_))
    )
}

fn failures_after_error(failed_starts: u32, awaits_sign_in: bool) -> u32 {
    if awaits_sign_in {
        1
    } else {
        failed_starts.saturating_add(1)
    }
}

/// The wait before the next start; after a start that worked and then ended, the base wait.
fn realtime_retry(failed_starts: u32) -> Duration {
    super::live_backoff::doubling(REALTIME_RETRY, REALTIME_RETRY_MAX, failed_starts)
}

/// New or changed message: fetch it into the cache; a new one from someone else may notify.
/// The chat list read a live event asks for (Rusty Teams' `event_resync`). A new message or a
/// thread change can mark a chat unread, rename it or add it; the folders only change on the
/// interval or after a reconnect.
fn event_resync(kind: EventKind, unknown: bool) -> Option<Resync> {
    (unknown || matches!(kind, EventKind::NewMessage | EventKind::ThreadUpdate))
        .then_some(Resync::Chats)
}

async fn handle_message_event(
    engine: Arc<Engine>,
    nudge: mpsc::UnboundedSender<Resync>,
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
        _ => {
            if let Some(resync) = event_resync(event.kind, false) {
                let _ = nudge.send(resync);
            }
            return;
        }
    };
    let unknown = matches!(outcome, Err(teams_core::Error::UnknownConversation(_)));
    if let Some(resync) = event_resync(event.kind, unknown) {
        let _ = nudge.send(resync);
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
        Command::OpenThread {
            channel_id,
            root_id,
        } => {
            if let Err(error) = engine.open_channel_thread(&channel_id, &root_id).await {
                log::warn!("channel thread not refreshed: {error}");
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

#[cfg(test)]
mod tests {
    use super::*;

    fn after(start: Instant, seconds: u64) -> Instant {
        start + Duration::from_secs(seconds)
    }

    #[test]
    fn sync_clock_reads_fully_every_two_minutes_until_live() {
        let start = Instant::now();
        let mut clock = SyncClock::default();
        assert_eq!(clock.due(false, start), Some(Resync::Full));
        clock.record(Resync::Full, start, true, true);
        assert_eq!(clock.due(false, after(start, 60)), None);
        assert_eq!(clock.due(false, after(start, 119)), Some(Resync::Full));
    }

    #[test]
    fn sync_clock_reads_the_chat_list_every_three_minutes_and_all_every_ten_while_live() {
        let start = Instant::now();
        let mut clock = SyncClock::default();
        assert_eq!(clock.due(true, start), Some(Resync::Full));
        clock.record(Resync::Full, start, true, true);
        assert_eq!(clock.due(true, after(start, 120)), None);
        assert_eq!(clock.due(true, after(start, 180)), Some(Resync::Chats));
        clock.record(Resync::Chats, after(start, 180), true, false);
        assert_eq!(clock.due(true, after(start, 300)), None);
        assert_eq!(clock.due(true, after(start, 360)), Some(Resync::Chats));
        // A chat list read for a new message counts too.
        clock.record(Resync::Chats, after(start, 340), true, false);
        assert_eq!(clock.due(true, after(start, 360)), None);
        assert_eq!(clock.due(true, after(start, 599)), Some(Resync::Full));
    }

    #[test]
    fn a_failed_read_is_tried_again_after_two_minutes_while_live() {
        let start = Instant::now();
        let mut clock = SyncClock::default();
        clock.record(Resync::Full, start, true, true);
        clock.record(Resync::Chats, after(start, 180), false, false);
        assert_eq!(clock.due(true, after(start, 240)), None);
        assert_eq!(clock.due(true, after(start, 299)), Some(Resync::Chats));
        // A reconnect's full read whose folders fail is tried again on the two minute cadence.
        clock.record(Resync::Full, after(start, 300), true, false);
        assert_eq!(clock.due(true, after(start, 360)), None);
        assert_eq!(clock.due(true, after(start, 420)), Some(Resync::Full));
        clock.record(Resync::Full, after(start, 420), true, true);
        assert_eq!(clock.due(true, after(start, 540)), None);
    }

    #[test]
    fn a_drop_or_message_loss_inside_a_start_reads_everything_again() {
        let mut gap = false;
        assert_eq!(resync_after(StatusKind::Connected, &mut gap), None);
        assert_eq!(resync_after(StatusKind::Disconnected, &mut gap), None);
        assert_eq!(
            resync_after(StatusKind::Connected, &mut gap),
            Some(Resync::Full)
        );
        assert_eq!(resync_after(StatusKind::Connected, &mut gap), None);
        assert_eq!(
            resync_after(StatusKind::MessageLoss, &mut gap),
            Some(Resync::Full)
        );
        assert_eq!(resync_after(StatusKind::Error, &mut gap), None);
        assert_eq!(
            resync_after(StatusKind::Connected, &mut gap),
            Some(Resync::Full)
        );
        assert!(!live_after(StatusKind::Error, true));
        assert!(live_after(StatusKind::MessageLoss, true));
        assert!(!live_after(StatusKind::MessageLoss, false));
    }

    #[test]
    fn new_messages_and_thread_changes_read_the_chat_list() {
        assert_eq!(
            event_resync(EventKind::NewMessage, false),
            Some(Resync::Chats)
        );
        assert_eq!(
            event_resync(EventKind::ThreadUpdate, false),
            Some(Resync::Chats)
        );
        assert_eq!(event_resync(EventKind::MessageUpdate, false), None);
        assert_eq!(
            event_resync(EventKind::MessageUpdate, true),
            Some(Resync::Chats)
        );
        assert!(Resync::Full.max(Resync::Chats) == Resync::Full);
    }

    #[test]
    fn a_start_that_drops_at_once_still_backs_off() {
        assert!(!start_worked(false, Duration::from_secs(5)));
        assert!(start_worked(false, REALTIME_PROVEN_AFTER));
        assert!(start_worked(true, Duration::ZERO));
        assert_eq!(realtime_retry(0), REALTIME_RETRY);
        assert_eq!(realtime_retry(3), REALTIME_RETRY * 4);
        assert_eq!(realtime_retry(30), REALTIME_RETRY_MAX);
    }

    #[test]
    fn a_start_that_awaits_a_sign_in_keeps_the_base_wait() {
        let failed = |error| awaits_sign_in(&chatsvc::Error::Session(error));
        assert!(failed(session::Error::LoginRequired("x".into())));
        assert!(failed(session::Error::NoFreshToken {
            scope: "s".into(),
            detail: "invalid_grant".into(),
        }));
        assert!(!failed(session::Error::NoAppTab));
        let mut failed_starts = 0;
        for _ in 0..4 {
            failed_starts = failures_after_error(failed_starts, true);
        }
        assert_eq!(realtime_retry(failed_starts), REALTIME_RETRY);
        failed_starts = failures_after_error(failed_starts, false);
        assert_eq!(realtime_retry(failed_starts), REALTIME_RETRY * 2);
    }

    #[test]
    fn only_a_connected_status_or_a_push_proves_the_connection() {
        let status = |kind| {
            RealtimeEvent::Status(chatsvc::StatusEvent {
                kind,
                detail: String::new(),
            })
        };
        assert!(proves_live(&status(StatusKind::Connected)));
        assert!(!proves_live(&status(StatusKind::Disconnected)));
    }
}
