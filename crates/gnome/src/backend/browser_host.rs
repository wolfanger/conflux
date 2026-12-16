//! The managed sign-in browser: a Chromium- or Firefox-based browser with its own profile that
//! runs headless and only shows a window when Microsoft asks the user to sign in.
//!
//! Ported from `crates/app/src/linux_browser.rs` (the GPUI app), without guest orgs, personal
//! Teams and tab parking, which the GNOME app does not offer yet. Keep the two in step when the
//! upstream sign-in flow changes.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use store::Store;
use store::account::Account;
use tokio::sync::{Notify, watch};

use super::{Connection, Event, EventSender, META_USER_ID, emit};

const STARTUP_WAIT: Duration = Duration::from_secs(20);
const RELAUNCH_WAIT: Duration = Duration::from_secs(5);
const POLL_STEP: Duration = Duration::from_millis(100);
const CHECK_WAIT: Duration = Duration::from_millis(250);
const HIDE_POLL: Duration = Duration::from_millis(500);
const HIDE_STABLE_CHECKS: u32 = 4;
// Chromium: MSAL key budget + CDP close + profile release; Firefox quits about 2 s after close.
const STOP_TIMEOUT: Duration = Duration::from_secs(6);
const META_EMAIL: &str = "me_email";

#[derive(Clone)]
pub struct BrowserHost(Arc<Host>);

struct Host {
    account: Account,
    events: EventSender,
    browser: OnceLock<browser::Browser>,
    /// Told when a sign-in finished: everything reconnects at once.
    reconnect: Arc<Notify>,
    /// The sign-in window did not open, even after a second start: Microsoft's next request
    /// for a sign-in leaves the hidden browser running; the banner's Sign In tries again.
    window_failed: AtomicBool,
}

impl BrowserHost {
    pub fn new(account: Account, events: EventSender, reconnect: Arc<Notify>) -> BrowserHost {
        BrowserHost(Arc::new(Host {
            account,
            events,
            browser: OnceLock::new(),
            reconnect,
            window_failed: AtomicBool::new(false),
        }))
    }

    /// Opens the sign-in window, as Rusty Teams' `open_login_window` (97e1a70c): a browser
    /// that did not come up gets one more start after the old one is killed; when that fails
    /// too, the hidden browser starts again, so the app keeps its Teams tab.
    async fn open_sign_in_window(&self, browser: &browser::Browser) {
        self.sign_in(Connection::SignIn);
        let Err(first) = browser.login_window().await else {
            self.0.window_failed.store(false, Ordering::SeqCst);
            return;
        };
        log::warn!("sign-in window did not open ({first}), trying again");
        let _ = browser.stop_or_kill().await;
        let Err(second) = browser.login_window().await else {
            self.0.window_failed.store(false, Ordering::SeqCst);
            return;
        };
        log::error!("sign-in window did not open again ({second}), back to the hidden browser");
        let _ = browser.stop_or_kill().await;
        if let Err(error) = browser.headless().await {
            log::error!("hidden browser did not start: {error}");
        }
        self.0.window_failed.store(true, Ordering::SeqCst);
        self.sign_in(Connection::NoBrowser(second.to_string()));
    }

    fn sign_in(&self, connection: Connection) {
        emit(&self.0.events, Event::Connection(connection));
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
                return Arc::new(session::CdpTransport::new(&endpoint(candidates[0])));
            }
        };
        let config = profile_config(config);
        let config = with_own_port(account, config, &candidates);
        let browser = browser::Browser::new(config);
        let endpoint = endpoint(browser.config().port);
        let meta = move |key: &str| {
            store
                .meta(key)
                .ok()
                .flatten()
                .filter(|value| !value.is_empty())
        };
        browser.set_login_hint({
            let meta = meta.clone();
            move || meta(META_EMAIL)
        });
        let _ = self.0.browser.set(browser.clone());
        // Single sign-on through the Microsoft identity broker (Intune), when the machine has one.
        tokio::spawn(browser::broker_sso(browser.clone(), move || {
            meta(META_USER_ID)
        }));

        let (init_done_tx, init_done_rx) = watch::channel(false);
        let headless_notify = Arc::new(Notify::new());
        let host = self.clone();
        let supervisor_browser = browser.clone();
        let supervisor_notify = headless_notify.clone();
        tokio::spawn(async move {
            let first_run = !Path::new(&supervisor_browser.config().profile).exists();
            if first_run {
                host.open_sign_in_window(&supervisor_browser).await;
            } else if let Err(error) = supervisor_browser.ensure_running().await {
                log::warn!("browser launch failed: {error}");
                host.sign_in(Connection::NoBrowser(error.to_string()));
            } else if supervisor_browser.is_visible_managed() {
                host.sign_in(Connection::SignIn);
            }
            let _ = init_done_tx.send(true);
            tokio::spawn(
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
                        if supervisor_browser.is_visible_managed() {
                            host.sign_in(Connection::SignIn);
                            continue;
                        }
                        // Opening it again would stop the hidden browser just brought back.
                        if host.0.window_failed.load(Ordering::SeqCst) {
                            continue;
                        }
                        log::info!("Teams sign-in required: opening the browser window");
                        host.open_sign_in_window(&supervisor_browser).await;
                    }
                    browser::BrowserEvent::Hung => log::warn!("browser hung, restarting"),
                    browser::BrowserEvent::Died => {
                        log::info!("browser closed, restarting if needed")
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

    /// Brings up the sign-in window on request (the banner's button).
    pub fn show_sign_in(&self) {
        let Some(browser) = self.0.browser.get().cloned() else {
            return;
        };
        if browser.is_visible_managed() || browser.is_busy() {
            return;
        }
        let host = self.clone();
        tokio::spawn(async move { host.open_sign_in_window(&browser).await });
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
            self.sign_in(Connection::Connecting);
            match browser.headless().await {
                Ok(()) => {
                    headless_notify.notify_waiters();
                    self.0.reconnect.notify_waiters();
                }
                Err(error) => {
                    log::error!("browser did not switch to headless: {error}");
                    self.sign_in(Connection::NoBrowser(error.to_string()));
                }
            }
        }
    }
}

fn has_signed_in_app_tab(tabs: &[browser::Tab]) -> bool {
    tabs.iter()
        .any(|tab| tab.app == Some(browser::App::Teams) && !tab.parked)
}

/// This app's own profile folder (`conflux-chrome`, ...), never the GPUI app's.
fn profile_config(config: browser::Config) -> browser::Config {
    let engine = match config.engine {
        browser::Engine::Chromium => "chrome",
        browser::Engine::Firefox => "firefox",
    };
    config.with_profile_name(&crate::paths::browser_profile(engine))
}

fn with_own_port(
    account: &Account,
    config: browser::Config,
    candidates: &[u16],
) -> browser::Config {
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

    fn diagnose(&self) -> session::BoxFuture<'_, session::Result<session::Diagnosis>> {
        Box::pin(async move {
            self.wait_if_busy().await;
            self.refuse_another_browser().await?;
            if self.browser.is_visible_managed() {
                return Ok(session::Diagnosis {
                    login_pending: true,
                    app_tab_open: false,
                });
            }
            let diagnosis = self.inner.diagnose().await?;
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
