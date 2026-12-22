//! The managed sign-in browser: a Chromium- or Firefox-based browser with its own profile that
//! runs headless and only shows a window when Microsoft asks the user to sign in.
//!
//! Ported from `crates/app/src/linux_browser.rs` (the GPUI app), without guest org sign-ins and
//! tab parking, which the GNOME app does not offer yet. A personal account's browser has its own
//! profile, opens `teams.live.com` and skips the identity broker, as there. Keep the two in step
//! when the upstream sign-in flow changes.

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use store::Store;
use store::account::Account;
use tokio::sync::{Notify, watch};

use super::{Connection, Event, EventSender, META_USER_ID, emit};
use crate::account::{AccountContext, TeamsContext};

const STARTUP_WAIT: Duration = Duration::from_secs(20);
const RELAUNCH_WAIT: Duration = Duration::from_secs(5);
const POLL_STEP: Duration = Duration::from_millis(100);
const CHECK_WAIT: Duration = Duration::from_millis(250);
const HIDE_POLL: Duration = Duration::from_millis(500);
const HIDE_STABLE_CHECKS: u32 = 4;
// Chromium: MSAL key budget + CDP close + profile release; Firefox quits about 2 s after close.
const STOP_TIMEOUT: Duration = Duration::from_secs(6);
/// How long the sign-in check may ask the browser: a Firefox that stopped answering on an open
/// BiDi connection would otherwise hold up the session start and the sync.
const STATUS_TIMEOUT: Duration = Duration::from_secs(8);
const META_EMAIL: &str = "me_email";
const META_UPN: &str = "me_upn";

#[derive(Clone)]
pub struct BrowserHost(Arc<Host>);

struct Host {
    account: Account,
    /// Work (`teams.cloud.microsoft`) or personal (`teams.live.com`).
    context: TeamsContext,
    events: EventSender,
    browser: OnceLock<browser::Browser>,
    /// Told when a sign-in finished: everything reconnects at once.
    reconnect: Arc<Notify>,
    /// A [`LoginLaunch`]: whether the sign-in window was opened since the app was last online.
    login_launch: AtomicU8,
    /// The browser closed with the sign-in window shown and it was let open once more by
    /// itself since the app was last online: a window the user closes again stays closed.
    reopened_after_close: AtomicBool,
    /// Why the sign-in window did not open, until it is opened again or the app is online: a
    /// sign-in asked for meanwhile is shown as that failure (Rusty Teams keeps its
    /// `BrowserSignInState::Failed` apart from the connection).
    window_failed: Mutex<Option<String>>,
    /// The email typed at the first start, for a work account's first sign-in.
    typed_email: Arc<TypedEmail>,
    /// The browser's loops (supervisor, broker sign-on, hiding after the sign-in); `stop` ends
    /// them, so none outlives the host when the app goes over to the personal path.
    loops: Mutex<Vec<tokio::task::AbortHandle>>,
}

/// Rusty Teams' `LoginLaunch`: Microsoft's requests for a sign-in open the window once until
/// the app is online again, so a window the user closed (or one that did not open) is not
/// opened again and again; the banner's Sign In opens it anyway.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum LoginLaunch {
    Idle = 0,
    Opening = 1,
    Shown = 2,
}

impl LoginLaunch {
    fn from_u8(value: u8) -> LoginLaunch {
        match value {
            1 => LoginLaunch::Opening,
            2 => LoginLaunch::Shown,
            _ => LoginLaunch::Idle,
        }
    }
}

/// The browser closed while the sign-in window was shown: `Some(Idle)` lets Microsoft's next
/// request open it again, the first time since the app was last online only.
fn launch_after_close(current: LoginLaunch, reopened: bool) -> Option<LoginLaunch> {
    (current == LoginLaunch::Shown && !reopened).then_some(LoginLaunch::Idle)
}

/// `Some(Opening)`: open the window. `force` is the banner's button, which may open it again
/// after the user closed it (Rusty Teams' `login_launch_decision`).
fn login_launch_decision(
    current: LoginLaunch,
    visible: bool,
    busy: bool,
    force: bool,
) -> Option<LoginLaunch> {
    if visible || busy {
        return None;
    }
    match current {
        LoginLaunch::Opening => None,
        LoginLaunch::Shown if !force => None,
        LoginLaunch::Idle | LoginLaunch::Shown => Some(LoginLaunch::Opening),
    }
}

impl BrowserHost {
    pub fn new(
        account: Account,
        events: EventSender,
        reconnect: Arc<Notify>,
        context: TeamsContext,
    ) -> BrowserHost {
        BrowserHost(Arc::new(Host {
            account,
            context,
            events,
            browser: OnceLock::new(),
            reconnect,
            login_launch: AtomicU8::new(LoginLaunch::Idle as u8),
            reopened_after_close: AtomicBool::new(false),
            window_failed: Mutex::new(None),
            typed_email: Arc::new(TypedEmail::new(crate::account::path(), context)),
            loops: Mutex::default(),
        }))
    }

    /// Runs one of the browser's loops until `stop`.
    fn spawn_loop(&self, work: impl std::future::Future<Output = ()> + Send + 'static) {
        let handle = tokio::spawn(work).abort_handle();
        if let Ok(mut loops) = self.0.loops.lock() {
            loops.retain(|running| !running.is_finished());
            loops.push(handle);
        }
    }

    /// A sync worked and live updates are not refused (also after a sign-in that needed no
    /// window): Microsoft's next request for a sign-in opens the window again.
    pub fn note_online(&self) {
        self.0
            .login_launch
            .store(LoginLaunch::Idle as u8, Ordering::SeqCst);
        self.0.reopened_after_close.store(false, Ordering::SeqCst);
        self.set_window_failed(None);
        // Also a sign-in that needed no window.
        self.0.typed_email.forget();
    }

    fn set_window_failed(&self, detail: Option<String>) {
        if let Ok(mut failed) = self.0.window_failed.lock() {
            *failed = detail;
        }
    }

    /// The connection as the window should show it: a sign-in asked for while the sign-in
    /// window could not open is that failure, with its Try Again.
    pub fn shown(&self, connection: Connection) -> Connection {
        let failed = self
            .0
            .window_failed
            .lock()
            .ok()
            .and_then(|failed| failed.clone());
        shown(connection, failed)
    }

    /// The browser shows the sign-in window, or its hidden Teams tab the sign-in page: a sync
    /// on tokens that have not expired yet does not make the app online.
    pub async fn awaits_sign_in(&self) -> bool {
        let Some(browser) = self.0.browser.get().cloned() else {
            return false;
        };
        if browser.is_visible_managed() {
            return true;
        }
        !browser.is_busy()
            && tokio::time::timeout(STATUS_TIMEOUT, browser.status())
                .await
                .is_ok_and(|status| {
                    status.is_ok_and(|status| status.login_state == browser::LoginState::Required)
                })
    }

    /// Opens the sign-in window unless it shows, is opening, or (unless `force`) was opened
    /// since the app was last online. Only one caller wins the compare-and-swap, so the banner
    /// and the watchdog cannot both open it.
    async fn request_sign_in_window(&self, browser: &browser::Browser, force: bool) {
        let current = LoginLaunch::from_u8(self.0.login_launch.load(Ordering::SeqCst));
        let decision = login_launch_decision(
            current,
            browser.is_visible_managed(),
            browser.is_busy(),
            force,
        );
        let Some(next) = decision else {
            return;
        };
        if self
            .0
            .login_launch
            .compare_exchange(
                current as u8,
                next as u8,
                Ordering::SeqCst,
                Ordering::SeqCst,
            )
            .is_err()
        {
            return;
        }
        self.set_window_failed(None);
        self.open_sign_in_window(browser).await;
        // Also when it failed: each request would otherwise stop the hidden browser just
        // brought back and fail again. The banner's button still tries again.
        self.0
            .login_launch
            .store(LoginLaunch::Shown as u8, Ordering::SeqCst);
    }

    /// Opens the sign-in window, as Rusty Teams' `open_login_window` (97e1a70c): a browser
    /// that did not come up gets one more start after the old one is killed; when that fails
    /// too, the hidden browser starts again, so the app keeps its Teams tab.
    async fn open_sign_in_window(&self, browser: &browser::Browser) {
        self.sign_in(Connection::SignIn);
        let Err(first) = browser.login_window().await else {
            return;
        };
        log::warn!("sign-in window did not open ({first}), trying again");
        let _ = browser.stop_or_kill().await;
        let Err(second) = browser.login_window().await else {
            return;
        };
        log::error!("sign-in window did not open again ({second}), back to the hidden browser");
        let _ = browser.stop_or_kill().await;
        if let Err(error) = browser.headless().await {
            log::error!("hidden browser did not start: {error}");
        }
        self.set_window_failed(Some(second.to_string()));
        self.sign_in(Connection::SignIn);
    }

    fn sign_in(&self, connection: Connection) {
        emit(&self.0.events, Event::Connection(self.shown(connection)));
    }

    /// Starts the browser (headless when a profile exists, else the sign-in window) and returns the
    /// transport the Teams session talks through. Must run inside the tokio runtime.
    pub fn start(&self, store: Arc<Store>) -> Arc<dyn session::Transport> {
        let account = &self.0.account;
        let candidates = account.port_candidates(browser::DEFAULT_PORT);
        let config = match browser::Config::detect() {
            Ok(config) => config,
            Err(error) => {
                log::warn!("no supported browser found: {error}");
                self.sign_in(Connection::NoBrowser(error.to_string()));
                // No transport rather than the default port: another program may listen there.
                return Arc::new(browser::PipeTransport::without_browser());
            }
        };
        let personal = self.0.context == TeamsContext::Personal;
        let config = profile_config(config, self.0.context);
        let config = with_own_port(account, config, &candidates);
        // Personal opens `teams.live.com` and has no MSAL cache to check (ADR 0031).
        let browser = if personal {
            browser::Browser::with_apps(config, &browser::PERSONAL_APPS)
        } else {
            browser::Browser::new(config)
        };
        let endpoint = endpoint(browser.config().port);
        let meta = move |key: &str| {
            store
                .meta(key)
                .ok()
                .flatten()
                .filter(|value| !value.is_empty())
        };
        browser.set_login_hint({
            let (meta, typed_email) = (meta.clone(), self.0.typed_email.clone());
            move || login_hint(&meta, &typed_email)
        });
        let _ = self.0.browser.set(browser.clone());
        // Single sign-on through the Microsoft identity broker (Intune), when the machine has
        // one. It holds work accounts only (ADR 0028).
        if !personal {
            self.spawn_loop(browser::broker_sso(browser.clone(), move || {
                meta(META_USER_ID)
            }));
        }

        let (init_done_tx, init_done_rx) = watch::channel(false);
        let headless_notify = Arc::new(Notify::new());
        let host = self.clone();
        let supervisor_browser = browser.clone();
        let supervisor_notify = headless_notify.clone();
        self.spawn_loop(async move {
            let first_run = !Path::new(&supervisor_browser.config().profile).exists();
            if first_run {
                host.request_sign_in_window(&supervisor_browser, false)
                    .await;
            } else if let Err(error) = supervisor_browser.ensure_running().await {
                log::warn!("browser launch failed: {error}");
                host.sign_in(Connection::NoBrowser(error.to_string()));
            } else if supervisor_browser.is_visible_managed() {
                // A sign-in window left open by the last run is the one shown since the app
                // was last online.
                host.0
                    .login_launch
                    .store(LoginLaunch::Shown as u8, Ordering::SeqCst);
                host.sign_in(Connection::SignIn);
            }
            let _ = init_done_tx.send(true);
            host.spawn_loop(
                host.clone()
                    .hide_after_login(supervisor_browser.clone(), supervisor_notify.clone()),
            );
            let mut watchdog = browser::Watchdog::spawn(
                supervisor_browser.clone(),
                browser::WatchdogConfig::default(),
            );
            while let Some(event) = watchdog.events.recv().await {
                match event {
                    browser::BrowserEvent::LoginRequired => {
                        // Shown, closed by the user or failed since the app was last online:
                        // the banner's Sign In stays the way to the window.
                        host.sign_in(Connection::SignIn);
                        log::info!("Teams sign-in required");
                        host.request_sign_in_window(&supervisor_browser, false)
                            .await;
                    }
                    browser::BrowserEvent::Hung => log::warn!("browser hung, restarting"),
                    browser::BrowserEvent::Died => {
                        log::info!("browser closed, restarting if needed");
                        // The sign-in window is gone with it: else the next sign-in never opens
                        // a window again and waits for one that is not there (Rusty Teams
                        // #1343). Once until the app is online: closing the window also quits
                        // the browser, and a user who closes it again is not asked again and
                        // again (the banner's Sign In still opens it).
                        let launch =
                            LoginLaunch::from_u8(host.0.login_launch.load(Ordering::SeqCst));
                        let reopened = host.0.reopened_after_close.load(Ordering::SeqCst);
                        if let Some(next) = launch_after_close(launch, reopened)
                            && host
                                .0
                                .login_launch
                                .compare_exchange(
                                    launch as u8,
                                    next as u8,
                                    Ordering::SeqCst,
                                    Ordering::SeqCst,
                                )
                                .is_ok()
                        {
                            host.0.reopened_after_close.store(true, Ordering::SeqCst);
                        }
                    }
                    browser::BrowserEvent::Started | browser::BrowserEvent::Restarted => {
                        if supervisor_browser.port_taken().await {
                            let error =
                                browser::BrowserError::PortTaken(supervisor_browser.config().port);
                            log::warn!("{error}: not using it");
                            host.sign_in(Connection::NoBrowser(error.to_string()));
                            continue;
                        }
                        if supervisor_browser.is_visible_managed() {
                            host.sign_in(Connection::SignIn);
                        }
                        supervisor_notify.notify_waiters();
                    }
                }
            }
        });
        Arc::new(Transport {
            inner: browser::session_transport(&browser, &endpoint),
            browser,
            init_done: init_done_rx,
            headless_notify,
        })
    }

    /// Brings up the sign-in window on request (the banner's button), also after the user
    /// closed it or it did not open.
    pub fn show_sign_in(&self) {
        self.spawn_sign_in_window(true);
    }

    /// Microsoft refused to renew the session: the sign-in window opens, once until the app is
    /// online again (Rusty Teams' `LoginRequired` request).
    pub fn sign_in_needed(&self) {
        self.spawn_sign_in_window(false);
    }

    fn spawn_sign_in_window(&self, force: bool) {
        let Some(browser) = self.0.browser.get().cloned() else {
            return;
        };
        let host = self.clone();
        tokio::spawn(async move { host.request_sign_in_window(&browser, force).await });
    }

    /// Closes the sign-in pages of these guest orgs left in the browser, as Rusty Teams'
    /// `close_stale_guest_logins` (Chromium only).
    pub fn close_tenant_login_tabs(&self, tenants: Vec<String>) {
        let Some(browser) = self.0.browser.get().cloned() else {
            return;
        };
        if tenants.is_empty() {
            return;
        }
        crate::runtime::spawn(async move {
            let closed = browser.close_tenant_login_tabs(&tenants).await;
            if closed > 0 {
                log::info!("closed {closed} stale guest org sign-in page(s)");
            }
        });
    }

    /// Closes the browser on quit, so its profile is released for the next start.
    pub async fn stop(&self) {
        if let Ok(mut loops) = self.0.loops.lock() {
            for running in loops.drain(..) {
                running.abort();
            }
        }
        if let Some(browser) = self.0.browser.get().cloned() {
            let _ = tokio::time::timeout(STOP_TIMEOUT, browser.stop()).await;
        }
    }

    /// Once the visible window shows a signed-in Teams with a usable token for a few polls in a
    /// row, moves the browser back to headless.
    async fn hide_after_login(self, browser: browser::Browser, headless_notify: Arc<Notify>) {
        let mut stable = 0;
        loop {
            tokio::time::sleep(HIDE_POLL).await;
            if browser.is_busy() || !browser.is_visible_managed() {
                stable = 0;
                continue;
            }
            let status = browser.status().await.ok();
            let loaded = status.as_ref().is_some_and(|status| {
                status.running
                    && status.mode == browser::Mode::Visible
                    && status.login_state == browser::LoginState::NotRequired
                    && has_signed_in_app_tab(&status.tabs)
            });
            if !loaded || !browser.teams_sign_in_ready().await {
                stable = 0;
                continue;
            }
            stable += 1;
            if stable < HIDE_STABLE_CHECKS {
                continue;
            }
            stable = 0;
            log::info!("Teams sign-in finished: moving the browser to the background");
            // Not online yet: a live start Microsoft still refuses opens no window again
            // until a sync shows the app online.
            self.sign_in(Connection::Connecting);
            match browser.headless().await {
                Ok(()) => {
                    headless_notify.notify_waiters();
                    // A permit, not only waiters: an org's reconnect loop that starts after
                    // this (first start, a switch) still reconnects once.
                    self.0.reconnect.notify_one();
                }
                Err(error) => {
                    log::error!("browser did not switch to headless: {error}");
                    self.sign_in(Connection::NoBrowser(error.to_string()));
                }
            }
        }
    }
}

/// A sign-in asked for while the window failed to open is that failure.
fn shown(connection: Connection, window_failed: Option<String>) -> Connection {
    match (connection, window_failed) {
        (Connection::SignIn, Some(detail)) => Connection::SignInFailed(detail),
        (connection, _) => connection,
    }
}

/// A Teams tab, work or personal, that is not parked (Rusty Teams' `has_signed_in_app_tab`).
fn has_signed_in_app_tab(tabs: &[browser::Tab]) -> bool {
    tabs.iter().any(|tab| {
        matches!(tab.app, Some(browser::App::Teams | browser::App::Personal)) && !tab.parked
    })
}

/// This app's own profile folder (`conflux-chrome`, `conflux-chrome-personal`, ...), never the
/// GPUI app's.
fn profile_config(config: browser::Config, context: TeamsContext) -> browser::Config {
    let engine = match config.engine {
        browser::Engine::Chromium => "chrome",
        browser::Engine::Firefox => "firefox",
    };
    config.with_profile_name(&crate::paths::browser_profile(engine, context))
}

/// Whose sign-in the Teams start URLs name, as Rusty Teams' `login_hint`: the account the app is
/// signed in as, by its user principal name, which Microsoft's sign-in matches and which can
/// differ from the mail address; until the first sign-in the email typed at the first start, so
/// Microsoft does not ask for it again. A cache that knows its user has signed in, perhaps as
/// another account, so the typed email no longer names it.
fn login_hint(meta: &impl Fn(&str) -> Option<String>, typed_email: &TypedEmail) -> Option<String> {
    meta(META_UPN)
        .or_else(|| meta(META_EMAIL))
        .or_else(|| match meta(META_USER_ID) {
            None => typed_email.get(),
            Some(_) => None,
        })
}

/// The email typed at the first start, for as long as it may name a work account's sign-in
/// (Rusty Teams' `TypedEmail`). A personal account's sign-in gets none.
struct TypedEmail {
    email: Mutex<Option<String>>,
    path: Option<std::path::PathBuf>,
}

impl TypedEmail {
    fn new(path: std::path::PathBuf, context: TeamsContext) -> TypedEmail {
        let path = (context == TeamsContext::Work).then_some(path);
        let email = path
            .as_deref()
            .and_then(|path| AccountContext::load(path).typed_email().map(str::to_owned));
        TypedEmail {
            email: Mutex::new(email),
            path,
        }
    }

    fn get(&self) -> Option<String> {
        self.email.lock().ok().and_then(|email| email.clone())
    }

    /// Once a sign-in finished the email names nobody: also in the file, for the next start.
    fn forget(&self) {
        let had = self
            .email
            .lock()
            .ok()
            .and_then(|mut email| email.take())
            .is_some();
        if had
            && let Some(path) = &self.path
            && let Err(error) = AccountContext::forget_typed_email(path)
        {
            log::warn!("typed email not forgotten: {error}");
        }
    }
}

/// The account's own port for a browser that listens on one (Firefox, `TEAMS_DEBUG_PORT`). A
/// Chromium browser on the debugging pipe has no port to probe, and a port a developer asked for
/// stays theirs (Rusty Teams' `with_own_port`). Firefox gets a random free port on every start,
/// or the one a Firefox left running on its profile serves (`browser::firefox_port`): a port
/// known in advance could be taken by another program before the app opens Firefox's only
/// session.
fn with_own_port(
    account: &Account,
    config: browser::Config,
    candidates: &[u16],
) -> browser::Config {
    if !config.listens_on_port() || config.debug_port_requested() {
        return config;
    }
    if let Some(port) = browser::firefox_port(&config) {
        return config.with_port(port);
    }
    let launcher = browser::SystemLauncher::new(config.clone());
    let fallbacks = account.fallback_ports(browser::DEFAULT_PORT);
    let port = browser::own_port_with_fallbacks(&launcher, candidates, &fallbacks)
        .unwrap_or(candidates[0]);
    config.with_port(port)
}

fn endpoint(port: u16) -> String {
    format!("http://127.0.0.1:{port}")
}

/// The session's view of the browser: waits while a sign-in window is up and refuses a browser
/// on our port that is not ours.
struct Transport {
    inner: Arc<dyn session::Transport>,
    browser: browser::Browser,
    init_done: watch::Receiver<bool>,
    headless_notify: Arc<Notify>,
}

impl Transport {
    async fn wait_if_busy(&self) {
        let deadline = tokio::time::Instant::now() + RELAUNCH_WAIT;
        while self.browser.is_busy() && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(POLL_STEP).await;
        }
    }

    async fn refuse_another_browser(&self) -> session::Result<()> {
        if !self.browser.port_taken().await {
            return Ok(());
        }
        let port = self.browser.config().port;
        Err(session::Error::NoBrowser {
            endpoint: format!("127.0.0.1:{port}"),
            reason: browser::BrowserError::PortTaken(port).to_string(),
        })
    }
}

impl session::Transport for Transport {
    fn supports_cdp(&self) -> bool {
        self.inner.supports_cdp()
    }

    fn supports_cookie_storage(&self) -> bool {
        self.inner.supports_cookie_storage()
    }

    fn check(&self) -> session::BoxFuture<'_, session::Result<()>> {
        Box::pin(async move {
            let mut init_done = self.init_done.clone();
            let _ = tokio::time::timeout(STARTUP_WAIT, init_done.wait_for(|done| *done)).await;
            let mut down_since: Option<tokio::time::Instant> = None;
            loop {
                self.refuse_another_browser().await?;
                let busy = self.browser.is_busy();
                let visible_login = self.browser.is_visible_managed();
                if !busy && !visible_login && self.inner.check().await.is_ok() {
                    return Ok(());
                }
                if visible_login && (busy || self.browser.is_running().await) {
                    down_since = None;
                    tokio::select! {
                        _ = self.headless_notify.notified() => {}
                        _ = tokio::time::sleep(CHECK_WAIT) => {}
                    }
                    continue;
                }
                let started = *down_since.get_or_insert_with(tokio::time::Instant::now);
                if started.elapsed() >= STARTUP_WAIT {
                    return self.inner.check().await;
                }
                tokio::time::sleep(CHECK_WAIT).await;
            }
        })
    }

    fn open(
        &self,
        app: session::App,
        with_events: bool,
    ) -> session::BoxFuture<'_, session::Result<Option<session::OpenedTab>>> {
        Box::pin(async move {
            self.wait_if_busy().await;
            self.refuse_another_browser().await?;
            if self.browser.is_visible_managed() {
                return Ok(None);
            }
            self.inner.open(app, with_events).await
        })
    }

    fn wake(&self, app: session::App) -> session::BoxFuture<'_, session::Result<()>> {
        Box::pin(async move {
            self.wait_if_busy().await;
            self.refuse_another_browser().await?;
            if self.browser.is_visible_managed() {
                return Ok(());
            }
            self.inner.wake(app).await
        })
    }

    fn diagnose(
        &self,
        apps: &'static [session::App],
    ) -> session::BoxFuture<'_, session::Result<session::Diagnosis>> {
        Box::pin(async move {
            self.wait_if_busy().await;
            self.refuse_another_browser().await?;
            if self.browser.is_visible_managed() {
                return Ok(session::Diagnosis {
                    login_pending: true,
                    app_tab_open: false,
                });
            }
            let diagnosis = self.inner.diagnose(apps).await?;
            if diagnosis.login_pending || diagnosis.app_tab_open {
                return Ok(diagnosis);
            }
            let sign_in_pending = self
                .browser
                .status()
                .await
                .is_ok_and(|status| status.login_state == browser::LoginState::Required);
            Ok(session::Diagnosis {
                login_pending: sign_in_pending,
                ..diagnosis
            })
        })
    }

    fn hold(&self, app: session::App, held: bool) {
        self.inner.hold(app, held)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn microsoft_opens_the_sign_in_window_once_and_the_banner_again() {
        assert_eq!(
            login_launch_decision(LoginLaunch::Idle, false, false, false),
            Some(LoginLaunch::Opening)
        );
        assert_eq!(
            login_launch_decision(LoginLaunch::Opening, false, false, true),
            None
        );
        assert_eq!(
            login_launch_decision(LoginLaunch::Shown, true, false, true),
            None
        );
        assert_eq!(
            login_launch_decision(LoginLaunch::Shown, false, false, false),
            None
        );
        assert_eq!(
            login_launch_decision(LoginLaunch::Shown, false, false, true),
            Some(LoginLaunch::Opening)
        );
        assert_eq!(
            login_launch_decision(LoginLaunch::Idle, false, true, true),
            None
        );
        for launch in [LoginLaunch::Idle, LoginLaunch::Opening, LoginLaunch::Shown] {
            assert_eq!(LoginLaunch::from_u8(launch as u8), launch);
        }
    }

    #[test]
    fn a_closed_sign_in_window_opens_again_by_itself_once_until_online() {
        // Closed (or the browser crashed) the first time: Microsoft's next request opens it.
        assert_eq!(
            launch_after_close(LoginLaunch::Shown, false),
            Some(LoginLaunch::Idle)
        );
        // Closed again before the app was online: it stays closed.
        assert_eq!(launch_after_close(LoginLaunch::Shown, true), None);
        // Not shown or still opening: nothing to undo.
        assert_eq!(launch_after_close(LoginLaunch::Idle, false), None);
        assert_eq!(launch_after_close(LoginLaunch::Opening, false), None);
    }

    #[test]
    fn the_typed_email_names_a_work_sign_in_until_the_cache_knows_its_user() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(crate::account::CONTEXT_FILE);
        AccountContext {
            context: TeamsContext::Work,
            account_key: "ada@contoso.example".into(),
        }
        .save(&path)
        .unwrap();
        let work = TypedEmail::new(path.clone(), TeamsContext::Work);
        let none = |_: &str| None;
        assert_eq!(
            login_hint(&none, &work).as_deref(),
            Some("ada@contoso.example")
        );
        let known_user = |key: &str| (key == META_USER_ID).then(|| "user-1".to_owned());
        assert_eq!(login_hint(&known_user, &work), None);
        let email = |key: &str| (key == META_EMAIL).then(|| "ada@contoso.example".to_owned());
        assert_eq!(
            login_hint(&email, &work).as_deref(),
            Some("ada@contoso.example")
        );
        // The UPN is what Microsoft's sign-in matches, also when the mail address differs.
        let upn = |key: &str| match key {
            META_EMAIL => Some("ada.lovelace@contoso.example".to_owned()),
            META_UPN => Some("alovelace@contoso.example".to_owned()),
            _ => None,
        };
        assert_eq!(
            login_hint(&upn, &work).as_deref(),
            Some("alovelace@contoso.example")
        );
        assert_eq!(
            login_hint(
                &none,
                &TypedEmail::new(path.clone(), TeamsContext::Personal)
            ),
            None
        );
        work.forget();
        assert_eq!(login_hint(&none, &work), None);
        assert_eq!(AccountContext::load(&path).typed_email(), None);
    }

    #[test]
    fn a_personal_teams_tab_counts_as_signed_in() {
        let tab = |app| browser::Tab {
            id: "t".into(),
            app: Some(app),
            host: Some("teams.live.com".into()),
            login: false,
            parked: false,
            web: true,
            secure: true,
        };
        assert!(has_signed_in_app_tab(&[tab(browser::App::Personal)]));
        assert!(has_signed_in_app_tab(&[tab(browser::App::Teams)]));
        assert!(!has_signed_in_app_tab(&[]));
    }

    #[test]
    fn only_a_browser_on_a_port_gets_the_accounts_port() {
        let to_local = |path: &str| path.to_owned();
        let inputs = browser::ConfigInputs {
            windows_variables: Default::default(),
            linux_data_dir: Some("/home/u/.local/share".into()),
            home_dir: None,
            to_local: &to_local,
        };
        let chromium =
            browser::Config::resolve(browser::Platform::Linux, browser::DEFAULT_PORT, &inputs)
                .unwrap();
        let account = Account::named("client").unwrap();
        let candidates = account.port_candidates(browser::DEFAULT_PORT);
        assert!(!candidates.contains(&browser::DEFAULT_PORT));
        // Chromium talks over its pipe: no port is probed or given out.
        assert!(chromium.uses_pipe());
        let piped = with_own_port(&account, chromium.clone(), &candidates);
        assert_eq!(piped.port, browser::DEFAULT_PORT);
        assert!(piped.uses_pipe());
        // Firefox speaks WebDriver BiDi only over a port: a random free one, not the account's,
        // as no Firefox runs on this profile.
        let mut firefox = chromium.clone();
        firefox.engine = browser::Engine::Firefox;
        assert!(firefox.listens_on_port() && !firefox.debug_port_requested());
        let own = with_own_port(&account, firefox, &candidates);
        assert!((10_000..32_768).contains(&own.port), "{}", own.port);
        // TEAMS_DEBUG_PORT: the developer's port stays, and Chromium listens on it.
        let requested = with_own_port(&account, chromium.with_debug_port(9333), &candidates);
        assert_eq!(requested.port, 9333);
        assert!(requested.listens_on_port());
    }

    #[test]
    fn a_sign_in_asked_for_after_the_window_failed_shows_the_failure() {
        let failed = Some("no display".to_owned());
        assert_eq!(
            shown(Connection::SignIn, failed.clone()),
            Connection::SignInFailed("no display".into())
        );
        assert_eq!(shown(Connection::Online, failed), Connection::Online);
        assert_eq!(shown(Connection::SignIn, None), Connection::SignIn);
    }
}
