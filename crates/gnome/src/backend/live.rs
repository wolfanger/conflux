//! The real Teams backend: sign-in browser, Teams session, sync engine, realtime socket.
//! Follows `crates/app-state/src/backend.rs` (the GPUI app's supervisor), trimmed to what the
//! GNOME app shows today: chats, channels, messages and notifications. A personal account runs
//! `personal.rs` and `personal_sync.rs` on the same sign-in browser instead, as Rusty Teams'
//! `supervise` hands it to `supervise_personal`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use chatsvc::{EventKind, MessageEvent, Realtime, RealtimeConfig, RealtimeEvent, StatusKind};
use futures_util::StreamExt;
use graph::Graph;
use session::{Session, SessionConfig, Transport};
use store::Store;
use teams_core::{ChatsvcFolderSource, CoreEvent, SyncEngine};
use tokio::sync::{Notify, mpsc, watch};

use super::browser_host::BrowserHost;
use super::live_backoff::Wakes;
use super::renewal_wait::RenewalWait;
use super::{
    Backend, Body, Command, Connection, Event, EventSender, Events, ReplyTo, Tasks, emit,
    incoming_for, reaction_failed, teams_reaction,
};
use crate::account::TeamsContext;
use crate::attachment::{Attachment, with_pictures};
use crate::i18n::{gettext, gettext_noop, tr};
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
/// Between two chats whose forwards cached without their original are read again, as Rusty
/// Teams' `FORWARD_HEAL_PAUSE`.
const FORWARD_HEAL_PAUSE: Duration = Duration::from_secs(2);
const REFRESH_SETTLE: Duration = Duration::from_secs(2);
const REALTIME_RETRY: Duration = Duration::from_secs(15);
/// Failed starts in a row double the wait up to this; each start looks up a token in the tab.
const REALTIME_RETRY_MAX: Duration = Duration::from_secs(5 * 60);
/// The longest wait while a start awaits a sign-in: one that finished without a window, or in
/// another app, is not signalled here (Rusty Teams keeps the base 15 s).
const REALTIME_SIGN_IN_MAX: Duration = Duration::from_secs(60);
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
/// The longest wait between tries to list the account's organizations.
const ORG_LIST_MAX_RETRY: Duration = Duration::from_secs(300);

/// What outlives a switch of organization: the sign-in browser and the call engine. Calls stay
/// on the home tenant's registration, as in Rusty Teams (`crates/app-state/src/backend.rs`).
#[derive(Clone)]
pub(crate) struct Shared {
    host: BrowserHost,
    transport: Arc<dyn Transport>,
    launcher: Arc<crate::calls::launcher::Launcher>,
    live_retry: Arc<Notify>,
    wakes: Wakes,
    /// A finished sign-in: the open org reconnects everything at once.
    reconnect: Arc<Notify>,
    /// The browser's and the call engine's events, passed on to the open org's channel.
    process: EventSender,
    route: Arc<std::sync::Mutex<EventSender>>,
}

impl Shared {
    /// What the offline banner reports is tried now, and so are live updates.
    fn try_again(&self) {
        self.wakes.try_again();
        self.live_retry.notify_one();
    }

    /// Closes the browser on quit, so its profile is released for the next start.
    pub(super) async fn stop(&self) {
        self.host.stop().await;
    }
}

/// Opens the cache of `orgs`' active organization and signs in to its tenant; for a personal
/// account its own cache and Teams Free (it has no organizations).
pub fn start(orgs: &Orgs, context: TeamsContext) -> std::io::Result<(Backend, Events)> {
    // The account selected in `paths::set_account`: its name gives the sign-in browser's ports.
    let account = store::account::process().clone();
    crate::paths::make_private(&crate::paths::data_dir());
    let store = match context {
        TeamsContext::Work => open_store(orgs)?,
        TeamsContext::Personal => {
            Store::open(&crate::paths::data_dir().join(crate::account::PERSONAL_DATABASE))
                .map(Arc::new)
                .map_err(|error| std::io::Error::other(error.to_string()))?
        }
    };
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
    let host = BrowserHost::new(account, process.clone(), reconnect.clone(), context);
    let transport = {
        let _runtime = crate::runtime::runtime().enter();
        host.start(store.clone())
    };
    let launcher = crate::calls::launcher::Launcher::new(
        crate::calls::load_mic(&store),
        crate::calls::load_device(&store, crate::calls::CAMERA_KEY),
    );
    if context == TeamsContext::Work {
        crate::calls::sounds::prefetch();
    }
    let shared = Shared {
        host,
        transport,
        launcher,
        live_retry,
        wakes: Wakes::default(),
        reconnect,
        process,
        route,
    };
    let backend = match context {
        TeamsContext::Work => start_org(shared, store, orgs, events),
        TeamsContext::Personal => start_personal(shared, store, events),
    };
    Ok((backend, event_receiver))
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

/// The home org's engine for chat files a guest org put in the home OneDrive. It keeps the
/// files it could not remove in the home org's cache, so the home org tries again.
fn home_files_engine(home: &Session) -> Arc<Engine> {
    let path = crate::paths::data_dir().join(crate::orgs::HOME_DATABASE);
    let store = Store::open(&path)
        .or_else(|error| {
            log::warn!("home cache not opened for attachment removals: {error}");
            Store::open_in_memory()
        })
        .expect("in-memory cache");
    Arc::new(SyncEngine::new(Graph::new(home.clone()), Arc::new(store)))
}

/// An org's engine on its own cache. `home_drive`: the home org's session and engine, for a guest
/// org whose chat files go there. The folder source reads the chat folders (pinned chats) and the
/// teams' layout, and every change of a team goes through it.
fn org_engine(
    session: &Session,
    home_drive: Option<(&Session, &Arc<Engine>)>,
    store: &Arc<Store>,
) -> Engine {
    let graph = Graph::new(session.clone());
    let engine = match home_drive {
        Some((home, owner)) => SyncEngine::new(graph.with_home_drive(home.clone()), store.clone())
            .with_home_engine(owner.clone()),
        None => SyncEngine::new(graph, store.clone()),
    };
    engine.with_folder_source(Arc::new(ChatsvcFolderSource::new(session)))
}

/// Why Teams did not answer a request, for the log: the error's own text can hold ids.
pub(super) fn logged_reason(error: &teams_core::Error) -> String {
    match error {
        teams_core::Error::Graph(graph::Error::Session(inner)) => match inner {
            // Status 0: the request got no answer.
            session::Error::Api { status, .. } if *status != 0 => format!("HTTP {status}"),
            session::Error::NoFreshToken { detail, .. } if detail.contains("Failed to fetch") => {
                "no connection".to_owned()
            }
            session::Error::LoginRequired(_) | session::Error::NoFreshToken { .. } => {
                "sign-in needed".to_owned()
            }
            _ => "no connection".to_owned(),
        },
        teams_core::Error::Unsupported(what) => format!("{what} is not supported"),
        teams_core::Error::Store(_) => "the cache failed".to_owned(),
        teams_core::Error::Folders(_) => {
            "the service failed or its answer was not usable".to_owned()
        }
        _ => "unexpected error".to_owned(),
    }
}

fn start_org(shared: Shared, store: Arc<Store>, orgs: &Orgs, events: EventSender) -> Backend {
    let tasks = Tasks::default();
    let (commands, receiver) = mpsc::unbounded_channel();
    let (engine_tx, engine_rx) = watch::channel(None);
    let guest = orgs.active_guest().cloned();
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
        shared.clone(),
        events.clone(),
    ));
    Backend {
        store,
        commands,
        demo: false,
        context: TeamsContext::Work,
        calls: crate::calls::Calls::Live(shared.launcher.clone()),
        live: Some(shared),
        engine: Some(engine_rx),
        personal: None,
        demo_folder: None,
        marks: Default::default(),
        events,
        tasks,
    }
}

/// A personal account: the page-fetch session in the browser's `teams.live.com` tab, its sync
/// and presence, and its commands. The call engine is never registered: the personal path has no
/// calls yet, and the window offers none.
fn start_personal(shared: Shared, store: Arc<Store>, events: EventSender) -> Backend {
    let tasks = Tasks::default();
    let (commands, receiver) = mpsc::unbounded_channel();
    let (session_tx, session_rx) = watch::channel(None);
    let without_device = super::personal::WithoutDevice::default();
    let connected = {
        let (store, events, tasks) = (store.clone(), events.clone(), tasks.clone());
        let without_device = without_device.clone();
        move |session: Session| {
            tasks.spawn(super::personal::presence_loop(
                session.clone(),
                store,
                events,
                without_device,
            ));
            let _ = session_tx.send(Some(session));
        }
    };
    tasks.spawn(super::personal_sync::supervise(
        store.clone(),
        shared.transport.clone(),
        shared.host.clone(),
        shared.wakes.clone(),
        events.clone(),
        connected,
    ));
    tasks.spawn(super::personal::handle_commands(
        receiver,
        session_rx.clone(),
        shared.host.clone(),
        shared.wakes.clone(),
        store.clone(),
        events.clone(),
        without_device.clone(),
    ));
    Backend {
        store,
        commands,
        demo: false,
        context: TeamsContext::Personal,
        calls: crate::calls::Calls::Live(shared.launcher.clone()),
        live: Some(shared),
        engine: None,
        personal: Some(super::personal::Personal::new(session_rx, without_device)),
        demo_folder: None,
        marks: Default::default(),
        events,
        tasks,
    }
}

pub(super) fn shorten(text: &str) -> String {
    text.chars().take(MAX_ERROR_CHARS).collect()
}

pub(super) fn connection_for(error: &session::Error) -> Connection {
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

/// Like [`connection_for`], but an expired Teams session waits for Teams to renew it, and a
/// real refusal by Microsoft (e.g. MFA, `invalid_grant`) ends any such wait at once (Rusty
/// Teams' `session_error_state`).
fn session_connection(error: &session::Error, renewal: &RenewalWait) -> Connection {
    if error.teams_session_expired() {
        return renewal.expired_by(&error.to_string());
    }
    if error.refresh_refused() || matches!(error, session::Error::LoginRequired(_)) {
        renewal.abort();
    }
    connection_for(error)
}

/// The browser showing the sign-in page wins over the wait for Teams to renew an expired
/// session, as after a sync that worked ([`connection_after_sync`]): the banner would otherwise
/// flip between Sign In and Connecting.
async fn browser_first(host: &BrowserHost, connection: Connection) -> Connection {
    if connection == Connection::Connecting && host.awaits_sign_in().await {
        Connection::SignIn
    } else {
        connection
    }
}

/// Shows a connection that came from an error. A sign-in it asks for opens the sign-in window
/// (`ask_window`: the home tenant's), as Rusty Teams does on every `LoginRequired` (its
/// `note_backend_event`); the host opens it once, and not again after the user closed it.
fn show_error_connection(
    events: &EventSender,
    host: &BrowserHost,
    connection: Connection,
    ask_window: bool,
) {
    let ask = ask_window && connection == Connection::SignIn;
    emit(events, Event::Connection(host.shown(connection)));
    if ask {
        host.sign_in_needed();
    }
}

fn connection_for_core(error: &teams_core::Error, renewal: &RenewalWait) -> Connection {
    match error {
        teams_core::Error::Graph(graph::Error::Session(inner)) => {
            session_connection(inner, renewal)
        }
        other => Connection::Offline(shorten(&other.to_string())),
    }
}

fn retry_after(connection: &Connection) -> Duration {
    match connection {
        Connection::UnsupportedAccount => UNSUPPORTED_RETRY,
        _ => CONNECT_RETRY,
    }
}

/// The work path was refused a personal Microsoft account: the account folder goes over to the
/// personal path (Rusty Teams' `refuse_consumer_token`, which relaunches into it).
fn follow_personal_account(events: &EventSender, connection: &Connection) {
    if *connection == Connection::UnsupportedAccount {
        emit(events, Event::SwitchToPersonal);
    }
}

/// `guest`: the open org when it is not the home tenant; `None` is the home tenant.
async fn supervise(
    store: Arc<Store>,
    shared: Shared,
    guest: Option<Org>,
    stale_guest_logins: Vec<String>,
    events: EventSender,
    engine_tx: watch::Sender<Option<Arc<Engine>>>,
    tasks: Tasks,
) {
    emit(&events, Event::Connection(Connection::Connecting));
    // Shared by the sync and live loops: an expired session gets time to renew itself.
    let renewal = Arc::new(RenewalWait::default());
    let home = loop {
        match Session::with_transport(shared.transport.clone(), SessionConfig::for_app()).await {
            Ok(session) => {
                renewal.renewed();
                break session;
            }
            Err(error) => {
                log::info!("Teams session not ready: {error}");
                let connection =
                    browser_first(&shared.host, session_connection(&error, &renewal)).await;
                let wait = retry_after(&connection);
                if guest.is_none() {
                    follow_personal_account(&events, &connection);
                }
                // The home session: its sign-in is the browser's.
                show_error_connection(&events, &shared.host, connection, true);
                super::live_backoff::sleep_or_try_again(wait, &shared.wakes.try_again, &events)
                    .await;
            }
        }
    };
    // The browser runs now: a guest org's sign-in page left open (e.g. after leaving that org)
    // goes, as in Rusty Teams.
    shared.host.close_tenant_login_tabs(stale_guest_logins);
    // Your ids in every org of the account, once the tenant list is read.
    let own_elsewhere = OwnIds::default();
    tasks.spawn(org_list(
        home.clone(),
        guest.as_ref().map(|org| org.id.clone()),
        own_elsewhere.clone(),
        events.clone(),
        tasks.clone(),
    ));
    tasks.spawn(msal_key_loop(home.clone()));
    // Signed in: register for calls, so this device rings too (once, on the home tenant).
    shared
        .launcher
        .begin(shared.transport.clone(), shared.process.clone());
    // Chat files of a guest org go to the home OneDrive: the guest tenant has none. Removing
    // one is the home org's job, saved in its cache, so a removal that fails is tried again
    // there (Rusty Teams' `with_home_engine`, #1282). Another org the account is a member of
    // has its own OneDrive (#1228).
    let (session, home_drive) = match &guest {
        Some(org) => (
            home.in_tenant(&org.id),
            (!org.member).then(|| home_files_engine(&home)),
        ),
        None => (home.clone(), None),
    };
    let build = || {
        let home_drive = home_drive.as_ref().map(|owner| (&home, owner));
        org_engine(&session, home_drive, &store)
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
    // The account's Read receipts setting, as Rusty Teams reads it at the start.
    let (chat_settings, settings_events) = (engine.clone(), events.clone());
    tokio::spawn(async move {
        match chat_settings.refresh_chat_settings().await {
            Ok(_) => emit(&settings_events, Event::ReceiptsChanged(None)),
            Err(error) => log::debug!("chat settings not read: {error}"),
        }
    });
    tasks.spawn(presence_resubscribe_loop(engine.clone()));
    let (nudge, nudges) = mpsc::unbounded_channel();
    let network_back = shared.wakes.network_back.clone();
    // Live updates arrive: the chat list and folders are read less often.
    let live = Arc::new(AtomicBool::new(false));
    // Microsoft refused the session's renewal at a live start: a sync that works is not online.
    let live_refused = Arc::new(AtomicBool::new(false));
    // The first chat list read began: a first live connect after it may have missed pushes.
    let first_read_started = Arc::new(AtomicBool::new(false));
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
        shared.host.clone(),
        LiveFlags {
            live: live.clone(),
            refused: live_refused.clone(),
            first_read_started: first_read_started.clone(),
            network_back: network_back.clone(),
            renewal: renewal.clone(),
            own_elsewhere: own_elsewhere.clone(),
        },
    ));
    refresh_loop(
        engine,
        events,
        nudges,
        shared.host.clone(),
        shared.wakes.try_again.clone(),
        guest.is_none(),
        LiveFlags {
            live,
            refused: live_refused,
            first_read_started,
            network_back,
            renewal,
            own_elsewhere,
        },
    )
    .await;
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
/// (Rusty Teams' `org_list`). Your ids in all of them go to `own_elsewhere`, for the open org's
/// notifications.
async fn org_list(
    home: Session,
    open_guest: Option<String>,
    own_elsewhere: OwnIds,
    events: EventSender,
    tasks: Tasks,
) {
    let mut retry = CONNECT_RETRY;
    loop {
        match chatsvc::list_tenants(&home).await {
            Ok(tenants) => {
                // An account that is a member of more than one tenant: its own id in the home
                // tenant tells which one is home (Rusty Teams #1228).
                let ambiguous = chatsvc::home_is_ambiguous(&tenants);
                let home_user_id = if ambiguous {
                    super::org_watch::own_object_id(&home).await
                } else {
                    None
                };
                let tenants = chatsvc::settle_home(tenants, home_user_id.as_deref());
                if !ambiguous || tenants.iter().any(|tenant| tenant.home) {
                    let own_ids = super::org_watch::own_ids(&home, &tenants).await;
                    if let Ok(mut known) = own_elsewhere.lock() {
                        known.clone_from(&own_ids);
                    }
                    // The home tenant is listed first.
                    let home_id = tenants
                        .iter()
                        .find(|tenant| tenant.home)
                        .map(|tenant| tenant.id.clone());
                    let mut orgs = Vec::with_capacity(tenants.len());
                    for tenant in tenants {
                        let org = Org {
                            id: tenant.id,
                            name: tenant.name,
                            guest: !tenant.home,
                            member: !tenant.home && !tenant.guest,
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
                                own_ids.clone(),
                                events.clone(),
                            ));
                        }
                        orgs.push(org);
                    }
                    emit(&events, Event::Orgs(orgs));
                    return;
                }
            }
            Err(error) => log::info!("organizations not loaded: {error}"),
        }
        if events.is_closed() {
            return;
        }
        tokio::time::sleep(retry).await;
        retry = (retry * 2).min(ORG_LIST_MAX_RETRY);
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
            CoreEvent::ChatUnreadMarkChanged {
                chat_id,
                marked_unread: false,
            } => Some(Event::UnreadMarkGone(chat_id)),
            CoreEvent::PinsChanged { conversation_id } => Some(Event::PinsChanged(conversation_id)),
            CoreEvent::AvatarsChanged { .. } => Some(Event::AvatarsChanged),
            CoreEvent::PresenceStatusChanged(status) => Some(Event::OwnStatus(status)),
            CoreEvent::PresenceChanged => Some(Event::PresenceChanged),
            CoreEvent::ActivityChanged => Some(Event::ActivityChanged),
            CoreEvent::ReceiptsChanged { conversation_id } => {
                Some(Event::ReceiptsChanged(Some(conversation_id)))
            }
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

/// Follows and reads presence, then caches it so the next start shows it at once. The window
/// asks for each person once, so what failed is tried again here, waiting longer each time.
async fn watch_presence(
    engine: &Engine,
    events: &EventSender,
    network_back: &Notify,
    user_ids: Vec<String>,
) {
    let mut failures = 0u32;
    loop {
        // Does nothing for people who are followed already.
        let followed = engine.watch_presence(&user_ids).await;
        if let Err(error) = &followed {
            log::debug!("presence not followed: {error}");
        }
        let read = engine.refresh_presence(&user_ids).await;
        match &read {
            Ok(()) => save_presence(engine, &user_ids),
            // A failed read leaves the old status standing: say so (Rusty Teams #1343).
            Err(error) => log::info!(
                "presence: read of {} people failed: {error}",
                user_ids.len()
            ),
        }
        if followed.is_ok() && read.is_ok() {
            return;
        }
        failures = failures.saturating_add(1);
        if !super::live_backoff::presence_pause(failures, network_back, events).await {
            return;
        }
    }
}

fn save_presence(engine: &Engine, user_ids: &[String]) {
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

/// What the sync loop and the live loop share about live updates.
struct LiveFlags {
    /// Live updates arrive, so reads are rarer.
    live: Arc<AtomicBool>,
    /// Microsoft refused the session's renewal at the last live start.
    refused: Arc<AtomicBool>,
    /// The first chat list read began.
    first_read_started: Arc<AtomicBool>,
    /// A read that works after failing: the network is back, and a live start waiting out its
    /// backoff starts now.
    network_back: Arc<Notify>,
    /// How long an expired session still waits for Teams to renew it.
    renewal: Arc<RenewalWait>,
    /// Your ids in the account's other orgs: what you wrote under one of them does not notify.
    own_elsewhere: OwnIds,
}

/// Your user ids in every org of the account (Rusty Teams' `own_ids`), empty until the tenant
/// list is read.
type OwnIds = Arc<std::sync::Mutex<Vec<String>>>;

/// `home`: the home tenant's sync, whose sign-in the browser window can do; a guest org's
/// shows in its banner, as its live updates do.
async fn refresh_loop(
    engine: Arc<Engine>,
    events: EventSender,
    mut nudges: mpsc::UnboundedReceiver<Resync>,
    host: BrowserHost,
    try_again: Arc<Notify>,
    home: bool,
    flags: LiveFlags,
) {
    let LiveFlags {
        live,
        refused: live_refused,
        first_read_started,
        network_back,
        renewal,
        own_elsewhere: _,
    } = flags;
    let mut sync_failing = false;
    // Try Again was chosen during the wait after a failed read.
    let mut asked = false;
    let mut forwards_healing = false;
    let mut clock = SyncClock::default();
    let mut interval = tokio::time::interval(SYNC_TICK);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        let resync = if std::mem::take(&mut asked) {
            Resync::Full
        } else {
            tokio::select! {
                // The wait after a failed read is over, but the next one is not due yet.
                _ = try_again.notified(), if sync_failing => {
                    emit(&events, Event::Connection(Connection::Connecting));
                    Resync::Full
                }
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
            }
        };
        let started = Instant::now();
        // Before the read: a live connect from here on may come after the chat list snapshot.
        first_read_started.store(true, Ordering::SeqCst);
        match engine.refresh_sidebar().await {
            Ok(_) => {
                if std::mem::take(&mut sync_failing) {
                    network_back.notify_waiters();
                }
                // Once per session, after the first chat list: forwards cached before their
                // original was kept get it, newest chats first (Rusty Teams 6300858c).
                if !std::mem::replace(&mut forwards_healing, true) {
                    let engine = engine.clone();
                    tokio::spawn(async move { engine.heal_all_forwards(FORWARD_HEAL_PAUSE).await });
                }
                let connection = connection_after_sync(
                    live_refused.load(Ordering::SeqCst),
                    host.awaits_sign_in().await,
                    &renewal,
                );
                if connection == Connection::Online {
                    host.note_online();
                    // Online also ends the wait for Teams to renew an expired session that
                    // only the sync saw, so the next expiry gets its own wait. Not before:
                    // live updates still refused keep it, as in Rusty Teams.
                    renewal.renewed();
                }
                emit(&events, Event::Connection(host.shown(connection)));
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
                // Pinned chats too old for the chat list are fetched on their own. Not all found
                // yet: the next full read comes sooner, as in Rusty Teams.
                let folder_chats = engine.fill_folder_chats().await;
                if let Err(error) = &folder_chats {
                    log::warn!("chats in folders not fetched: {}", logged_reason(error));
                }
                let complete = folders.is_ok() && matches!(folder_chats, Ok(true));
                clock.record(resync, started, true, complete);
                match folders {
                    // After a full refresh, attachments of a discarded send that could not be
                    // removed then are removed now, as Rusty Teams does (#1282).
                    Ok(_) if resync == Resync::Full => {
                        let discards = engine.clone();
                        tokio::spawn(async move {
                            if discards.retry_discarded_attachments().await.is_err() {
                                log::info!("attachments: discard retry interrupted");
                            }
                        });
                    }
                    Ok(_) => {}
                    Err(error) => {
                        log::warn!("chat folders not refreshed: {}", logged_reason(&error));
                    }
                }
            }
            Err(error) => {
                clock.record(resync, started, false, false);
                sync_failing = true;
                log::warn!("sidebar refresh failed: {error}");
                let connection = browser_first(&host, connection_for_core(&error, &renewal)).await;
                let wait = retry_after(&connection);
                follow_personal_account(&events, &connection);
                show_error_connection(&events, &host, connection, home);
                asked = super::live_backoff::sleep_or_try_again(wait, &try_again, &events).await;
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
    host: BrowserHost,
    flags: LiveFlags,
) {
    let LiveFlags {
        live,
        refused: live_refused,
        first_read_started,
        network_back,
        renewal,
        own_elsewhere,
    } = flags;
    let mut gap = LiveGap::default();
    // Failed starts back off, as Rusty Teams' since 85bd0e43.
    let mut failed_starts = 0u32;
    // Starts in a row that found the browser on the sign-in page.
    let mut pending_starts = 0u32;
    // The last failure, logged once while the start waits for a sign-in.
    let mut last_failure: Option<String> = None;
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
        // The start failed for a sign-in: the wait stays short.
        let awaiting_sign_in;
        match start {
            Ok(mut realtime) => {
                log::info!("live updates connected");
                network_back.notify_waiters();
                // A live connection needs a fresh chat token: the session works.
                renewal.renewed();
                awaiting_sign_in = false;
                pending_starts = 0;
                last_failure = None;
                let started = tokio::time::Instant::now();
                let mut proven = false;
                // Signed in again: sync now, so the app shows itself online without waiting.
                if live_refused.swap(false, Ordering::SeqCst) {
                    let _ = nudge.send(Resync::Full);
                }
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
                            let was_live = live.load(Ordering::SeqCst);
                            live.store(live_after(status.kind, was_live), Ordering::SeqCst);
                            if status.kind == StatusKind::Connected && !was_live {
                                // Statuses pushed while live updates were down are lost, and
                                // the subscription may be gone: read them again.
                                let engine = engine.clone();
                                tokio::spawn(async move {
                                    if let Err(error) = engine.presence_reconnected().await {
                                        log::info!(
                                            "presence: refresh after reconnect failed: {error}"
                                        );
                                    }
                                });
                            }
                            let read_started = first_read_started.load(Ordering::SeqCst);
                            if let Some(resync) = gap.resync_after(status.kind, read_started) {
                                let _ = nudge.send(resync);
                            }
                        }
                        _ => {}
                    }
                    match event {
                        RealtimeEvent::Message(message) => {
                            engine.handle_pin_event(&message);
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
                                own_elsewhere.clone(),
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
                gap.lost();
                // A start that drops before it worked counts as a failed one, or it would loop
                // at the base wait.
                if start_worked(proven, started.elapsed()) {
                    failed_starts = 0;
                } else {
                    failed_starts = failed_starts.saturating_add(1);
                }
                log::info!(
                    "live updates disconnected, reconnecting in {} s",
                    realtime_wait(failed_starts, awaiting_sign_in).as_secs()
                );
            }
            Err(error) => {
                live.store(false, Ordering::SeqCst);
                gap.lost();
                // Waiting for a sign-in backs off too, up to a minute: a finished one wakes
                // this at once (`reconnect_loop`), as the network coming back does
                // (`network_back`).
                failed_starts = failed_starts.saturating_add(1);
                pending_starts = if live_start_waits_for_sign_in(&error) {
                    pending_starts.saturating_add(1)
                } else {
                    0
                };
                awaiting_sign_in = awaits_sign_in(&error);
                // Waiting for a sign-in gives the same line every few seconds: once is enough.
                let failure = error.to_string();
                if !awaiting_sign_in || last_failure.as_ref() != Some(&failure) {
                    log::warn!(
                        "live updates did not start (try {failed_starts}, next in {} s): {failure}",
                        realtime_wait(failed_starts, awaiting_sign_in).as_secs()
                    );
                }
                last_failure = Some(failure);
                // Microsoft refused the session's renewal: retrying cannot heal it, a sign-in
                // can, so the app asks for one, as Rusty Teams does (#297, #1343). So does a
                // login that ran out (an expired Teams session first waits for Teams to renew
                // it), and the browser found on the sign-in page at two starts in a row: one can
                // be Teams signing in by itself on its way. A guest org's refusal shows in its
                // sync. Any other failure clears the mark, and a sync shows the app online again
                // without waiting for its turn.
                let refused = session.tenant().is_none()
                    && (live_start_refused(&error)
                        || live_session_expired(&error)
                        || pending_starts >= SIGN_IN_PENDING_STARTS);
                if live_refused.swap(refused, Ordering::SeqCst) && !refused {
                    let _ = nudge.send(Resync::Full);
                }
                if refused {
                    let connection = match &error {
                        chatsvc::Error::Session(inner) => session_connection(inner, &renewal),
                        _ => Connection::SignIn,
                    };
                    let ask = connection == Connection::SignIn;
                    emit(&events, Event::Connection(host.shown(connection)));
                    if ask {
                        host.sign_in_needed();
                    }
                }
                if session::is_consumer_token_refused(&error.to_string()) {
                    follow_personal_account(&events, &Connection::UnsupportedAccount);
                    emit(&events, Event::Connection(Connection::UnsupportedAccount));
                }
            }
        }
        let wait = super::live_backoff::jittered(realtime_wait(failed_starts, awaiting_sign_in));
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

/// Whether pushes may have been missed since live updates last worked (Rusty Teams' `LiveGap`,
/// cc22327d).
#[derive(Debug, Default)]
struct LiveGap {
    open: bool,
    connected: bool,
}

impl LiveGap {
    fn lost(&mut self) {
        self.open = true;
    }

    /// The resync this status asks for: a full one after a connect that follows a loss, or a
    /// message loss. The first connect reads the chat list again when the first read started
    /// before it: that read may have taken its snapshot before the socket subscribed.
    fn resync_after(&mut self, kind: StatusKind, read_started: bool) -> Option<Resync> {
        match kind {
            StatusKind::Connected => {
                let first = !std::mem::replace(&mut self.connected, true);
                if std::mem::take(&mut self.open) {
                    Some(Resync::Full)
                } else if first && read_started {
                    Some(Resync::Chats)
                } else {
                    None
                }
            }
            StatusKind::MessageLoss => Some(Resync::Full),
            StatusKind::Disconnected | StatusKind::Error => {
                self.lost();
                None
            }
        }
    }
}

/// Microsoft refused to renew the session at a live start (Rusty Teams' `live_start_refused`).
fn live_start_refused(error: &chatsvc::Error) -> bool {
    matches!(error, chatsvc::Error::Session(inner) if inner.refresh_refused())
}

/// Every refresh token in Teams web ran out at a live start (Rusty Teams'
/// `live_session_expired`).
fn live_session_expired(error: &chatsvc::Error) -> bool {
    matches!(error, chatsvc::Error::Session(inner) if inner.teams_session_expired())
}

/// How many live starts in a row find the browser on the sign-in page before the app asks for
/// a sign-in (Rusty Teams' `SIGN_IN_PENDING_STARTS`). One can be Teams that signs in by itself
/// and only passes there.
const SIGN_IN_PENDING_STARTS: u32 = 2;

/// The browser's tab shows the sign-in page (Rusty Teams' `live_start_waits_for_sign_in`).
fn live_start_waits_for_sign_in(error: &chatsvc::Error) -> bool {
    matches!(error, chatsvc::Error::Session(inner) if inner.sign_in_pending())
}

/// What a sync that worked says about the connection: online, unless live updates were refused
/// (Rusty Teams' `connection_after_sync`) or the browser waits for a sign-in. Chats can still
/// load on access tokens that have not expired yet, and calling that online would hide the
/// sign-in the session needs (and open a window the user closed again). Refused live updates
/// of an expired session keep `Connecting` while Teams may still renew it.
fn connection_after_sync(
    live_refused: bool,
    browser_awaits_sign_in: bool,
    renewal: &RenewalWait,
) -> Connection {
    if browser_awaits_sign_in {
        Connection::SignIn
    } else if live_refused {
        renewal.refused()
    } else {
        Connection::Online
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

/// The wait before the next start; after a start that worked and then ended, the base wait.
fn realtime_retry(failed_starts: u32) -> Duration {
    super::live_backoff::doubling(REALTIME_RETRY, REALTIME_RETRY_MAX, failed_starts)
}

/// The same, at most [`REALTIME_SIGN_IN_MAX`] while the last start awaited a sign-in.
fn realtime_wait(failed_starts: u32, awaiting_sign_in: bool) -> Duration {
    let wait = realtime_retry(failed_starts);
    if awaiting_sign_in {
        wait.min(REALTIME_SIGN_IN_MAX)
    } else {
        wait
    }
}

/// The session was refused, or its tab shows the sign-in page after that (Rusty Teams'
/// `awaits_sign_in`).
fn awaits_sign_in(error: &chatsvc::Error) -> bool {
    live_start_refused(error)
        || live_session_expired(error)
        || matches!(
            error,
            chatsvc::Error::Session(session::Error::LoginRequired(_))
        )
}

/// The chat list read a live event asks for (Rusty Teams' `event_resync`). A new message or a
/// thread change can mark a chat unread, rename it or add it; the folders only change on the
/// interval or after a reconnect.
fn event_resync(kind: EventKind, unknown: bool) -> Option<Resync> {
    (unknown || matches!(kind, EventKind::NewMessage | EventKind::ThreadUpdate))
        .then_some(Resync::Chats)
}

/// New or changed message: fetch it into the cache; a new one from someone else may notify.
async fn handle_message_event(
    engine: Arc<Engine>,
    nudge: mpsc::UnboundedSender<Resync>,
    events: EventSender,
    own_elsewhere: OwnIds,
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
    let own_elsewhere = own_elsewhere
        .lock()
        .map(|ids| ids.clone())
        .unwrap_or_default();
    if let Some(record) = records.get(&message_id)
        && let Some(incoming) = incoming_for(store, record, me.as_deref(), &own_elsewhere)
    {
        emit(&events, Event::Incoming(incoming));
    }
}

/// UI commands. `ShowSignIn` and `TryAgain` work at once; the others wait until the session is
/// up.
async fn handle_commands(
    mut commands: mpsc::UnboundedReceiver<Command>,
    engine_rx: watch::Receiver<Option<Arc<Engine>>>,
    shared: Shared,
    events: EventSender,
) {
    while let Some(command) = commands.recv().await {
        match command {
            Command::ShowSignIn => {
                shared.host.show_sign_in();
                continue;
            }
            Command::TryAgain => {
                shared.try_again();
                continue;
            }
            _ => {}
        }
        let engine = engine_rx.borrow().clone();
        let network_back = shared.wakes.network_back.clone();
        if let Some(engine) = engine {
            let events = events.clone();
            tokio::spawn(
                async move { run_command(&engine, &events, &network_back, command).await },
            );
            continue;
        }
        // Without a session nothing that reaches other people waits unseen: a message comes
        // back, a reaction, edit or delete says it failed, typing is dropped. The rest (opening,
        // reading, status) waits for the session, each on its own so nothing queues behind it.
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
            Command::Team { reply, .. } => {
                let _ = reply.try_send(Err(not_connected()));
            }
            Command::ChangeChat { reply, .. } => {
                let _ = reply.try_send(Err(not_connected()));
            }
            Command::MayChangePicture(reply) => {
                let _ = reply.try_send(Err(crate::calls::meeting::not_connected()));
            }
            Command::ChangeOwnPicture { reply, .. } => {
                let _ = reply.try_send(Err(crate::calls::meeting::not_connected()));
            }
            Command::NewChat { body, .. } => emit(
                &events,
                Event::NewChatFailed {
                    body,
                    error: not_connected(),
                },
            ),
            Command::React { .. }
            | Command::Edit { .. }
            | Command::Delete { .. }
            | Command::PinChat { .. }
            | Command::ListChat { .. } => emit(
                &events,
                Event::Failed(tr!("Not done: {reason}", reason = not_connected())),
            ),
            Command::Forward { done, .. } | Command::SendVoice { done, .. } => {
                let _ = done.try_send(Err(not_connected()));
            }
            Command::LoadAutomaticReplies { done } => {
                let _ = done.try_send(Err(format!(
                    "{}: {}",
                    super::automatic_replies_load_failed(),
                    not_connected(),
                )));
            }
            Command::SetAutomaticReplies { done, .. } => {
                let _ = done.try_send(Err(format!(
                    "{}: {}",
                    super::automatic_replies_save_failed(),
                    not_connected(),
                )));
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
                let (mut engine_rx, events) = (engine_rx.clone(), events.clone());
                tokio::spawn(async move {
                    let engine = match engine_rx.wait_for(Option::is_some).await {
                        Ok(engine) => engine.clone().expect("engine is set"),
                        Err(_) => return,
                    };
                    run_command(&engine, &events, &network_back, command).await;
                });
            }
        }
    }
}

async fn change_own_picture(
    engine: &SyncEngine,
    picture: Option<teams_core::GroupPicture>,
) -> Result<(), String> {
    let meta = |key| engine.store().meta(key).ok().flatten();
    let me = meta(super::META_USER_ID).ok_or("your own id is not known yet")?;
    let done = match picture {
        Some(picture) => engine.set_own_picture(&me, picture).await,
        None => {
            // Without it everybody would see an empty picture.
            let name = meta(super::META_DISPLAY_NAME)
                .filter(|name| !name.trim().is_empty())
                .ok_or("your own name is not known yet")?;
            engine.remove_own_picture(&me, &name).await
        }
    };
    done.map_err(|error| error.to_string())
}

fn not_connected() -> String {
    gettext("not connected to Teams yet")
}

async fn run_command(
    engine: &Engine,
    events: &EventSender,
    network_back: &Notify,
    command: Command,
) {
    match command {
        Command::MayChangePicture(reply) => {
            let answer = engine.own_picture_allowed().await;
            if let Err(error) = &answer {
                log::warn!("not known whether the picture may change: {error}");
            }
            let _ = reply.try_send(answer.map_err(|error| error.to_string()));
        }
        Command::ChangeOwnPicture { picture, reply } => {
            let answer = change_own_picture(engine, picture).await;
            if let Err(error) = &answer {
                log::warn!("own picture not changed: {error}");
            }
            let _ = reply.try_send(answer);
        }
        Command::ChangeChat {
            chat_id,
            change,
            reply,
        } => {
            let store = engine.store();
            let me = store.meta(super::META_USER_ID).ok().flatten();
            let answer = super::chats::change(engine, store, me.as_deref(), &chat_id, change).await;
            if let Err(error) = &answer {
                log::warn!("chat not changed: {error}");
            }
            emit(events, Event::SidebarChanged);
            let _ = reply.try_send(answer.map_err(|error| error.to_string()));
        }
        Command::PinChat {
            chat_id,
            pinned,
            done,
        } => match super::pins::change(engine, &chat_id, pinned).await {
            Ok(()) => {
                let _ = done.try_send(());
            }
            Err(error) => {
                log::warn!("pinned chats not changed: {}", logged_reason(&error));
                emit(events, Event::Failed(super::pin_failed(pinned)));
            }
        },
        Command::ListChat {
            chat_id,
            change,
            done,
        } => match super::chat_list::change(engine, &chat_id, &change).await {
            Ok(()) => {
                // A chat only the cache knows comes back without a word of the engine.
                emit(events, Event::SidebarChanged);
                let _ = done.try_send(());
            }
            Err(error) => {
                log::warn!("chat list not changed: {}", logged_reason(&error));
                emit(events, Event::Failed(change.failed()));
            }
        },
        Command::Team { request, reply } => {
            let redraws = request.redraws();
            let (answer, changed) = super::teams::ask(engine, request).await;
            if let Err(error) = &answer {
                log::warn!("team request failed: {error}");
            }
            if changed {
                emit(events, Event::SidebarChanged);
            }
            if let Some(id) = redraws {
                emit(events, Event::MessagesChanged(id));
            }
            let _ = reply.try_send(answer);
        }
        Command::FollowThread {
            channel_id,
            root_id,
            follow,
            done,
        } => {
            let followed = engine
                .set_post_followed(&channel_id, &root_id, follow)
                .await;
            if let Ok(Some(error)) = &followed {
                log::debug!("post follow annotation not written: {error}");
            }
            let followed = followed
                .map(|_| ())
                .map_err(|error| shorten(&error.to_string()));
            let _ = done.try_send(followed);
        }
        Command::Open(id) => {
            if let Err(error) = engine.fetch_newer(&id).await {
                log::warn!("conversation not refreshed: {error}");
            }
            // Who has seen your messages, read when a chat opens as in Rusty Teams; channels
            // are left out there. Live updates keep it current from then on.
            if let Err(error) = engine.refresh_receipts(&id).await {
                log::debug!("read receipts not read: {error}");
            }
            // Which threads you follow, and which have replies you have not read.
            if engine.store().channel_threaded(&id).unwrap_or(false) {
                engine.read_thread_states(&id, THREAD_STATES_AGE).await;
                emit(events, Event::MessagesChanged(id));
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
        Command::LoadOlder {
            conversation_id,
            loaded,
        } => {
            let gap = || super::history::gap(engine.store(), &conversation_id);
            let before = gap();
            let page = engine.load_older(&conversation_id).await;
            // The page may hold only messages the cache already had behind the gap.
            if gap() != before {
                emit(events, Event::MessagesChanged(conversation_id));
            }
            match page {
                Ok(page) => {
                    if let Some(loaded) = loaded {
                        let _ = loaded.try_send(page.len());
                    }
                }
                Err(error) => log::warn!("older messages not loaded: {error}"),
            }
        }
        // The engine tells the list when the page starts and ends loading (`SidebarChanged`).
        Command::LoadOlderChats { done } => {
            if let Err(error) = engine.load_older_chats().await {
                log::warn!("older chats not loaded: {error}");
            }
            let _ = done.try_send(());
        }
        Command::Send {
            conversation_id,
            body,
            thread_root_id,
            quote_ids,
            share_in_main,
            files,
        } => {
            let sent = send(
                engine,
                events,
                &conversation_id,
                &body,
                Placement::from(thread_root_id.as_deref(), share_in_main, &quote_ids),
                &files,
            )
            .await;
            if let Err(error) = sent {
                log::warn!("message not sent: {}", error.cause);
                emit(
                    events,
                    Event::SendFailed {
                        conversation_id,
                        reply: ReplyTo {
                            thread_root_id,
                            quote_ids,
                            share_in_main,
                        },
                        body,
                        files,
                        error: error.shown(),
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
                log::warn!("post not sent: {}", error.cause);
                emit(
                    events,
                    Event::SendFailed {
                        reply: ReplyTo::default(),
                        conversation_id: channel_id,
                        body,
                        files,
                        error: error.shown(),
                    },
                );
            }
        }
        Command::MarkRead(id) => {
            if let Err(error) = engine.mark_read(&id).await {
                log::debug!("not marked read: {error}");
            }
        }
        Command::MarkAllRead {
            chat_ids,
            channels,
            done,
        } => {
            futures_util::stream::iter(chat_ids)
                .for_each_concurrent(super::MARK_ALL_LANES, |id| async move {
                    if let Err(error) = engine.mark_read(&id).await {
                        log::debug!("not marked read: {error}");
                    }
                })
                .await;
            if channels && let Err(error) = engine.mark_all_channels_read().await {
                log::warn!("channels not marked read: {error}");
                emit(
                    events,
                    Event::Failed(shorten(&format!("{}: {error}", super::mark_all_failed()))),
                );
            }
            emit(events, Event::SidebarChanged);
            let _ = done.try_send(());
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
        Command::ShowSignIn | Command::TryAgain => {}
        Command::SetReadReceipts { on, saved } => {
            let done = match engine
                .save_chat_setting(teams_core::ChatSettingChange::ReadReceipts(on))
                .await
            {
                Ok(_) => {
                    emit(events, Event::ReceiptsChanged(None));
                    true
                }
                Err(error) => {
                    log::warn!("read receipts setting not saved: {error}");
                    emit(events, Event::Failed(setting_failed()));
                    false
                }
            };
            let _ = saved.try_send(done);
        }
        Command::SetAvailability(forced) => {
            if let Err(error) = engine.set_own_availability(forced).await {
                log::warn!("status not set: {error}");
                emit(events, Event::StatusFailed(gettext_noop("Status failed")));
                let _ = engine.refresh_own_status().await;
            }
        }
        Command::SetStatusNote(note) => {
            if let Err(error) = engine.set_own_status_note(note).await {
                log::warn!("status message not set: {error}");
                emit(
                    events,
                    Event::StatusFailed(gettext_noop("Status message failed")),
                );
                let _ = engine.refresh_own_status().await;
            }
        }
        Command::WatchPresence(user_ids) => {
            watch_presence(engine, events, network_back, user_ids).await
        }
        Command::LoadAutomaticReplies { done } => {
            let _ = done.try_send(super::out_of_office::load(engine.remote()).await);
        }
        Command::SetAutomaticReplies { replies, done } => {
            let saved = super::out_of_office::save(engine.remote(), &replies).await;
            let worked = saved.is_ok();
            let _ = done.try_send(saved);
            if worked {
                // Teams turns Out of office on and off from the mailbox; it may take a moment.
                for wait in AUTOMATIC_REPLIES_STATUS_READS {
                    tokio::time::sleep(wait).await;
                    if let Err(error) = engine.refresh_own_status().await {
                        log::debug!("status not read after automatic replies: {error}");
                    }
                }
            }
        }
        Command::React {
            conversation_id,
            message_id,
            reaction,
            on,
        } => {
            // teams-core wants the emoji, as Rusty Teams sends it; a name fails in a chat.
            let reaction = teams_reaction(&reaction);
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
                emit(events, Event::Failed(reaction_failed()));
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
                emit(events, Event::Failed(edit_failed()));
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
                let text = if undo {
                    restore_failed()
                } else {
                    delete_failed()
                };
                emit(events, Event::Failed(text.to_owned()));
            }
        }
        Command::SendVoice {
            conversation_id,
            clip,
            done,
        } => {
            let outcome = engine
                .send_voice_note(&conversation_id, &clip.bytes, clip.seconds)
                .await
                .map(|_| ())
                .map_err(|error| {
                    log::warn!("voice message not sent: {error}");
                    shorten(&error.to_string())
                });
            let _ = done.try_send(outcome);
        }
        Command::Forward {
            source_conversation_id,
            target_conversation_id,
            message_ids,
            comment,
            done,
        } => {
            // teams-core reads the target again, which announces the forward there.
            let outcome = engine
                .forward_messages(
                    &source_conversation_id,
                    &target_conversation_id,
                    &message_ids,
                    &comment,
                )
                .await
                .map(|_| ())
                .map_err(|error| {
                    log::warn!("message not forwarded: {error}");
                    shorten(&error.to_string())
                });
            let _ = done.try_send(outcome);
        }
        Command::Typing {
            conversation_id,
            thread_root_id,
        } => {
            if let Err(error) = engine
                .send_typing(&conversation_id, thread_root_id.as_deref())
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
                        reply: ReplyTo::default(),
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

fn edit_failed() -> String {
    gettext("Could not edit the message")
}

fn setting_failed() -> String {
    gettext("Could not save the setting")
}

/// When your status is read again after automatic replies were saved: at once, and twice more
/// while Teams catches up with the mailbox.
const AUTOMATIC_REPLIES_STATUS_READS: [Duration; 3] = [
    Duration::ZERO,
    Duration::from_secs(15),
    Duration::from_secs(60),
];
fn delete_failed() -> String {
    gettext("Could not delete the message")
}

fn restore_failed() -> String {
    gettext("Could not restore the message")
}

/// Threads read less than this ago are not read again when their channel opens.
const THREAD_STATES_AGE: std::time::Duration = std::time::Duration::from_secs(60);

/// Where a message goes.
enum Placement<'a> {
    /// A chat message, or a channel reply in that post's thread.
    Message {
        thread_root_id: Option<&'a str>,
        /// A reply in a chat's thread that shows in the chat as well.
        share_in_main: bool,
    },
    /// A reply quoting these messages, in a channel in that post's thread.
    Quote {
        thread_root_id: Option<&'a str>,
        share_in_main: bool,
        ids: Vec<&'a str>,
    },
    /// A new channel post.
    Post,
}

impl<'a> Placement<'a> {
    fn from(thread_root_id: Option<&'a str>, share_in_main: bool, quote_ids: &'a [String]) -> Self {
        if quote_ids.is_empty() {
            return Placement::Message {
                thread_root_id,
                share_in_main,
            };
        }
        Placement::Quote {
            thread_root_id,
            share_in_main,
            ids: quote_ids.iter().map(String::as_str).collect(),
        }
    }
}

/// Why a message did not go out. The name of the file it failed at is for the user, not the log.
struct NotSent {
    file: Option<String>,
    cause: String,
}

impl NotSent {
    fn shown(&self) -> String {
        match &self.file {
            Some(file) => shorten(&format!("{file}: {}", self.cause)),
            None => shorten(&self.cause),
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
    files: &[Attachment],
) -> Result<(), NotSent> {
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
    files: &[Attachment],
    uploads: &mut Vec<teams_core::UploadedFile>,
) -> Result<(), NotSent> {
    let share_in_main = match placement {
        Placement::Message { share_in_main, .. } | Placement::Quote { share_in_main, .. } => {
            share_in_main
        }
        Placement::Post => false,
    };
    let mut extras = teams_core::MessageExtras {
        share_in_main,
        ..teams_core::MessageExtras::default()
    };
    let channel = matches!(engine.store().channel(conversation_id), Ok(Some(_)));
    let mut used = 0;
    let mut pointed = String::new();
    for file in files {
        let name = file.name();
        let failed = |error: &dyn std::fmt::Display| NotSent {
            file: Some(name.clone()),
            cause: error.to_string(),
        };
        let bytes = match file {
            Attachment::File(path) => Arc::new(
                tokio::fs::read(path)
                    .await
                    .map_err(|error| failed(&error))?,
            ),
            Attachment::Gif(gif) => {
                pointed.push_str(&crate::gifs::html(gif));
                continue;
            }
            Attachment::Sticker(sticker) => {
                pointed.push_str(&crate::gifs::sticker_html(sticker));
                continue;
            }
            Attachment::Picture(picture) => {
                let (shown, before) = (picture.clone(), used);
                let (image, after) = tokio::task::spawn_blocking(move || {
                    let mut used = before;
                    (shown.inline(channel, &mut used), used)
                })
                .await
                .map_err(|error| failed(&error))?;
                used = after;
                if let Some(image) = image {
                    extras.images.push(image);
                    continue;
                }
                // Too large to be part of the message.
                picture.bytes.clone()
            }
        };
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
            .ok_or_else(|| failed(&gettext("the upload has no id")))?;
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
    let html = with_pictures(&(html + &pointed), extras.images.len());
    let mentions = &body.mentions;
    let sent = match placement {
        Placement::Quote {
            thread_root_id,
            ids,
            ..
        } => {
            engine
                .reply_in_thread_with_extras(
                    conversation_id,
                    &ids,
                    thread_root_id,
                    &html,
                    mentions,
                    &extras,
                )
                .await
        }
        Placement::Message { thread_root_id, .. } => {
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
    sent.map(|_| ()).map_err(|error| NotSent {
        file: None,
        cause: error.to_string(),
    })
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// A browser without a Teams tab.
    struct NoTab;

    impl Transport for NoTab {
        fn check(&self) -> session::BoxFuture<'_, session::Result<()>> {
            Box::pin(async { Ok(()) })
        }

        fn open(
            &self,
            _app: session::App,
            _with_events: bool,
        ) -> session::BoxFuture<'_, session::Result<Option<session::OpenedTab>>> {
            Box::pin(async { Ok(None) })
        }

        fn wake(&self, _app: session::App) -> session::BoxFuture<'_, session::Result<()>> {
            Box::pin(async { Ok(()) })
        }

        fn diagnose(
            &self,
            _apps: &'static [session::App],
        ) -> session::BoxFuture<'_, session::Result<session::Diagnosis>> {
            Box::pin(async { Err(session::Error::NoAppTab) })
        }
    }

    pub(in crate::backend) async fn session_without_a_tab() -> Session {
        let transport: Arc<dyn Transport> = Arc::new(NoTab);
        Session::with_transport(transport, SessionConfig::for_app())
            .await
            .unwrap()
    }

    /// Without its folder source an engine refuses pins and team changes before asking Teams.
    #[tokio::test(start_paused = true)]
    async fn an_orgs_engine_asks_teams_for_the_folders() {
        let session = session_without_a_tab().await;
        let store = Arc::new(Store::open_in_memory().unwrap());
        let owner = Arc::new(org_engine(&session, None, &store));
        for engine in [
            org_engine(&session, None, &store),
            org_engine(&session, Some((&session, &owner)), &store),
        ] {
            let error = engine.refresh_folder_list().await.unwrap_err();
            assert!(
                matches!(error, teams_core::Error::Graph(graph::Error::Session(_))),
                "{error}"
            );
        }
    }

    #[test]
    fn a_logged_reason_tells_the_cause_without_the_errors_text() {
        let reason = |error| logged_reason(&teams_core::Error::Graph(graph::Error::Session(error)));
        let api = |status| {
            session::Error::api(status, "https://host/19:abc", serde_json::json!("19:abc"))
        };
        let token = |detail: &str| session::Error::NoFreshToken {
            scope: "chat".to_owned(),
            detail: detail.to_owned(),
        };
        assert_eq!(reason(api(404)), "HTTP 404");
        assert_eq!(reason(api(0)), "no connection");
        assert_eq!(reason(token("TypeError: Failed to fetch")), "no connection");
        assert_eq!(reason(token("expired")), "sign-in needed");
        let folders = logged_reason(&teams_core::Error::Folders("19:abc".to_owned()));
        assert!(!folders.contains("19:abc"), "{folders}");
    }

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
    fn a_reconnect_or_message_loss_resyncs_but_the_first_connect_does_not() {
        let mut gap = LiveGap::default();
        assert_eq!(gap.resync_after(StatusKind::Connected, false), None);
        assert_eq!(gap.resync_after(StatusKind::Connected, true), None);
        assert_eq!(gap.resync_after(StatusKind::Disconnected, true), None);
        assert_eq!(
            gap.resync_after(StatusKind::Connected, true),
            Some(Resync::Full)
        );
        assert_eq!(gap.resync_after(StatusKind::Connected, true), None);
        assert_eq!(
            gap.resync_after(StatusKind::MessageLoss, true),
            Some(Resync::Full)
        );
        assert_eq!(gap.resync_after(StatusKind::Error, true), None);
        assert_eq!(
            gap.resync_after(StatusKind::Connected, true),
            Some(Resync::Full)
        );
        // A start that failed or dropped leaves a gap for the next start's connect.
        gap.lost();
        assert_eq!(
            gap.resync_after(StatusKind::Connected, true),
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
    fn a_refused_live_start_asks_for_a_sign_in_even_when_chats_load() {
        let refused = |error| live_start_refused(&chatsvc::Error::Session(error));
        assert!(refused(session::Error::NoFreshToken {
            scope: "s".into(),
            detail: "invalid_grant".into(),
        }));
        assert!(!refused(session::Error::NoAppTab));
        let renewal = RenewalWait::default();
        assert_eq!(
            connection_after_sync(true, false, &renewal),
            Connection::SignIn
        );
        assert_eq!(
            connection_after_sync(false, true, &renewal),
            Connection::SignIn
        );
        assert_eq!(
            connection_after_sync(false, false, &renewal),
            Connection::Online
        );
    }

    #[test]
    fn an_expired_teams_session_waits_but_a_refusal_asks_to_sign_in() {
        let renewal = RenewalWait::default();
        let error = |detail: &str| session::Error::NoFreshToken {
            scope: "s".into(),
            detail: detail.into(),
        };
        let mfa = error(" (token refresh failed in teams: invalid_grant: AADSTS50076: MFA)");
        assert_eq!(session_connection(&mfa, &renewal), Connection::SignIn);
        let expired = error(
            " (token refresh failed in teams: interaction_required: Teams web asks to sign in again)",
        );
        assert_eq!(
            session_connection(&expired, &renewal),
            Connection::Connecting
        );
        let core = teams_core::Error::Graph(graph::Error::Session(expired));
        assert_eq!(connection_for_core(&core, &renewal), Connection::Connecting);
        // Live updates refused while the session expired: the sync keeps waiting too, unless
        // the browser itself shows the sign-in.
        assert_eq!(
            connection_after_sync(true, false, &renewal),
            Connection::Connecting
        );
        assert_eq!(
            connection_after_sync(true, true, &renewal),
            Connection::SignIn
        );
        // A refusal by Microsoft ends the wait.
        assert_eq!(session_connection(&mfa, &renewal), Connection::SignIn);
        assert_eq!(
            connection_after_sync(true, false, &renewal),
            Connection::SignIn
        );
    }

    #[test]
    fn a_start_awaiting_a_sign_in_waits_a_minute_at_most() {
        let awaits = |error| awaits_sign_in(&chatsvc::Error::Session(error));
        assert!(awaits(session::Error::LoginRequired("x".into())));
        assert!(awaits(session::Error::NoFreshToken {
            scope: "s".into(),
            detail: "invalid_grant".into(),
        }));
        assert!(!awaits(session::Error::NoAppTab));
        // Teams web renews its tokens itself: the login ran out, which a sign-in heals.
        let renewing = || session::Error::NoFreshToken {
            scope: "s".into(),
            detail: " (token refresh failed in teams: Teams web renews its tokens itself)".into(),
        };
        assert!(live_session_expired(&chatsvc::Error::Session(renewing())));
        assert!(awaits(renewing()));
        assert!(!live_session_expired(&chatsvc::Error::Session(
            session::Error::LoginRequired("x".into())
        )));
        assert_eq!(realtime_wait(1, true), REALTIME_RETRY);
        assert_eq!(realtime_wait(2, true), REALTIME_RETRY * 2);
        assert_eq!(realtime_wait(10, true), REALTIME_SIGN_IN_MAX);
        assert_eq!(realtime_wait(10, false), REALTIME_RETRY_MAX);
    }

    #[test]
    fn only_the_open_sign_in_page_counts_as_waiting() {
        let login = |detail: &str| {
            chatsvc::Error::Session(session::Error::LoginRequired(detail.to_owned()))
        };
        assert!(live_start_waits_for_sign_in(&login(
            "sign in in the browser window"
        )));
        assert!(!live_start_waits_for_sign_in(&login(
            "the Teams web app is not granted x"
        )));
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
