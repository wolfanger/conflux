//! The Teams call engine for a signed-in account. Follows the Rusty Teams `CallLauncher`
//! (`crates/ui/state/src/call/launcher.rs`): the engine starts once the Teams session works,
//! retries when it cannot register, and a call placed before it is ready waits for it. When
//! Microsoft refuses the session, a call says a sign-in is needed rather than blaming the
//! connection (#1160).

use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use calling::{
    AcceptMode, CallControl, CallEngine, CallHandle, CallSpec, CallState, CallUpdate, DeviceChoice,
    EndReason, EngineConfig, EngineEvent, MicSettings, call_channel,
};
use session::{Session, SessionConfig, Transport};
use tokio::sync::{Notify, OnceCell, watch};
use tokio::time::Instant;

use crate::backend::{Event, EventSender};
use crate::i18n::gettext;

const START_RETRY_STEPS: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(5),
];
const START_RETRY_STEADY: Duration = Duration::from_secs(10);
const READY_WAIT: Duration = Duration::from_secs(30);
const STOP_WAIT: Duration = Duration::from_secs(3);
/// Teams' text when the call service cannot be reached.
pub fn not_ready() -> String {
    gettext("Could not reach the Teams calling service. Check your connection and try again.")
}

/// Rusty Teams' `calls.notice.sign_in_needed`: Microsoft refuses the session, so waiting cannot
/// help, a sign-in can.
pub fn sign_in_needed() -> String {
    gettext("Microsoft asks you to sign in again before you can use calls and meetings.")
}

/// Why a call cannot start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NotReady {
    Unreachable,
    SignInNeeded,
}

impl NotReady {
    fn text(self) -> String {
        match self {
            NotReady::Unreachable => not_ready(),
            NotReady::SignInNeeded => sign_in_needed(),
        }
        .to_owned()
    }
}

/// Microsoft refused the session at an engine start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Refused {
    /// Teams may still renew the session on its own (`renewal_wait`).
    expired: bool,
    /// Teams web itself asks for the sign-in, so the sign-in window stays open until it is done.
    teams_asks: bool,
}

#[derive(Debug, Clone, Copy, Default)]
struct StartState {
    /// Starts begun so far, and the number of the last one that failed.
    begun: u64,
    failed: u64,
    refused: Option<Refused>,
    /// Since when the session counts as expired. Another failure keeps it: live updates can fail
    /// before the start gets to the refused token.
    expired_since: Option<Instant>,
    sign_in: bool,
}

/// How the engine starts go, for the calls that wait for one (Rusty Teams' `Starts`).
#[derive(Debug, Default)]
struct Starts {
    state: watch::Sender<StartState>,
    /// Cuts the pause before the next start short.
    wake: Notify,
}

impl Starts {
    fn begin(&self) {
        self.state.send_modify(|state| state.begun += 1);
    }

    fn failed(&self, refused: Option<Refused>) {
        self.state.send_modify(|state| {
            state.failed = state.begun;
            state.refused = refused;
            state.sign_in = match refused {
                Some(Refused { expired: true, .. }) => {
                    let since = *state.expired_since.get_or_insert_with(Instant::now);
                    since.elapsed() >= crate::backend::RENEWAL_WAIT
                }
                Some(_) => {
                    state.expired_since = None;
                    true
                }
                None => false,
            };
        });
    }
}

pub struct Launcher {
    engine: watch::Sender<Option<CallEngine>>,
    starts: Arc<Starts>,
    default_mic: Mutex<MicSettings>,
    default_camera: Mutex<DeviceChoice>,
    started: AtomicBool,
    /// The engine's sessions, kept across retries: a fresh session would forget the token
    /// cooldown.
    sessions: Arc<OnceCell<(Session, Session)>>,
}

/// How a call starts: the camera on or off, and whether it runs beside a held call (consult).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StartOptions {
    pub camera: bool,
    pub concurrent: bool,
}

impl Launcher {
    pub fn new(mic: MicSettings, camera: DeviceChoice) -> Arc<Launcher> {
        Arc::new(Launcher {
            engine: watch::channel(None).0,
            starts: Arc::default(),
            default_mic: Mutex::new(mic),
            default_camera: Mutex::new(camera),
            started: AtomicBool::new(false),
            sessions: Arc::new(OnceCell::new()),
        })
    }

    /// After a sign-in, token waits may start again at once, as Rusty Teams' `reconnect_loop`
    /// lets the sync sessions do.
    pub fn end_token_cooldowns(&self) {
        if let Some((session, poll_session)) = self.sessions.get() {
            session.end_token_cooldowns();
            poll_session.end_token_cooldowns();
        }
    }

    /// Starts the engine once; later calls do nothing. Rings and ring ends go to `events`.
    pub fn begin(self: &Arc<Self>, transport: Arc<dyn Transport>, events: EventSender) {
        if self.started.swap(true, Ordering::SeqCst) {
            return;
        }
        let launcher = self.clone();
        let sessions = self.sessions.clone();
        crate::runtime::spawn(async move {
            let (engine, mut engine_events) = start_with_retry(
                || start_engine(transport.clone(), sessions.clone()),
                &launcher.starts,
                start_refused,
                &START_RETRY_STEPS,
                START_RETRY_STEADY,
            )
            .await;
            log::info!("calls: engine ready");
            engine.set_default_mic(*launcher.default_mic.lock().expect("mic lock"));
            engine.set_default_camera(launcher.default_camera.lock().expect("camera lock").clone());
            launcher.engine.send_replace(Some(engine));
            while let Some(event) = engine_events.recv().await {
                let event = match event {
                    EngineEvent::Incoming(ring) => Event::Ring(ring),
                    EngineEvent::RingEnded { ring_id, kind, .. } => {
                        Event::RingEnded { ring_id, kind }
                    }
                    EngineEvent::CallbackSocket(status) => {
                        log::info!("calls: callback socket {:?}", status.kind);
                        continue;
                    }
                };
                let _ = events.send(event).await;
            }
        });
    }

    fn engine(&self) -> Option<CallEngine> {
        self.engine.borrow().clone()
    }

    async fn ready_engine(&self) -> Result<CallEngine, String> {
        wait_until_ready(self.engine.subscribe(), &self.starts, READY_WAIT)
            .await
            .map_err(NotReady::text)
    }

    /// Whether the sign-in window helps. Without Teams web asking for the sign-in, the window
    /// would take the chat token that still works for a finished sign-in and close at once.
    pub fn teams_asks_for_sign_in(&self) -> bool {
        let refused = self.starts.state.borrow().refused;
        refused.is_some_and(|refused| refused.teams_asks)
    }

    pub fn set_default_mic(&self, mic: MicSettings) {
        *self.default_mic.lock().expect("mic lock") = mic;
        if let Some(engine) = self.engine() {
            engine.set_default_mic(mic);
        }
    }

    pub fn set_default_camera(&self, camera: DeviceChoice) {
        *self.default_camera.lock().expect("camera lock") = camera.clone();
        if let Some(engine) = self.engine() {
            engine.set_default_camera(camera);
        }
    }

    pub fn start_call(&self, spec: CallSpec, camera: bool) -> CallHandle {
        self.start(
            spec,
            StartOptions {
                camera,
                concurrent: false,
            },
        )
    }

    /// A call beside the held one, to consult before a transfer.
    pub fn start_consult(&self, spec: CallSpec) -> CallHandle {
        self.start(
            spec,
            StartOptions {
                camera: false,
                concurrent: true,
            },
        )
    }

    fn start(&self, spec: CallSpec, options: StartOptions) -> CallHandle {
        let (handle, control) = call_channel();
        match self.engine() {
            Some(engine) => engine.start_call_on(spec, options.concurrent, options.camera, control),
            None => {
                let (ready, starts) = (self.engine.subscribe(), self.starts.clone());
                crate::runtime::spawn(async move {
                    queue_outgoing(ready, &starts, READY_WAIT, spec, options, control).await
                });
            }
        }
        handle
    }

    /// Looks up a meeting from its meeting ID and passcode (`meetingCode`, `passcode`).
    pub async fn resolve_meeting(
        &self,
        meeting_data: serde_json::Value,
    ) -> Result<calling::MeetingTarget, String> {
        self.ready_engine()
            .await?
            .resolve_meeting(&meeting_data)
            .await
            .map_err(|error| error.to_string())
    }

    /// Microsoft's background pictures: the catalog and the first thumbnails, into the cache
    /// (Rusty Teams' `refresh_backgrounds`).
    pub async fn refresh_backgrounds(
        &self,
        cache: &calling::BackgroundCache,
        thumbnails: usize,
    ) -> Option<Vec<calling::DefaultBackground>> {
        let session = self.ready_engine().await.ok()?.session();
        let catalog = cache.refresh_catalog(&session).await.ok()?;
        for image in catalog.iter().take(thumbnails) {
            let _ = cache.ensure_thumbnail(&session, image).await;
        }
        Some(catalog)
    }

    /// One of Microsoft's background pictures, downloaded into the cache once.
    pub async fn download_background(
        &self,
        cache: &calling::BackgroundCache,
        image: &calling::DefaultBackground,
    ) -> Option<std::path::PathBuf> {
        let session = self.ready_engine().await.ok()?.session();
        cache.ensure_image(&session, image).await.ok()
    }

    /// Waits for the engine, and asks for a new start when there is none yet.
    pub async fn ready(&self) -> Result<(), String> {
        self.ready_engine().await.map(drop)
    }

    /// The running meeting of a meeting chat, if there is one.
    pub async fn live_meeting(
        &self,
        thread_id: &str,
    ) -> Result<Option<calling::meeting::LiveMeeting>, String> {
        let session = self.engine().ok_or_else(not_ready)?.session();
        calling::meeting::fetch_live_meeting(&session, thread_id)
            .await
            .map_err(|error| {
                log::warn!("calls: running call not read: {error}");
                super::lookup_failed()
            })
    }

    /// `beside`: another call waits on hold meanwhile.
    pub async fn accept_ring(
        &self,
        ring_id: u64,
        mode: AcceptMode,
        beside: bool,
    ) -> Option<CallHandle> {
        self.ready_engine()
            .await
            .ok()?
            .accept_ring(ring_id, mode, beside)
            .await
    }

    pub fn decline_ring(&self, ring_id: u64) {
        if let Some(engine) = self.engine() {
            engine.decline_ring(ring_id);
        }
    }

    /// Unregisters from Teams calling, so this device stops ringing.
    pub async fn stop(&self) {
        if let Some(engine) = self.engine() {
            let _ = tokio::time::timeout(STOP_WAIT, engine.stop()).await;
        }
    }
}

/// A refusal by Microsoft at an engine start (Rusty Teams' `start_refused`).
fn start_refused(error: &calling::Error) -> Option<Refused> {
    let (calling::Error::Session(error) | calling::Error::Realtime(chatsvc::Error::Session(error))) =
        error
    else {
        return None;
    };
    // A personal account has its own way out, see `start_with_retry`.
    if session::is_consumer_token_refused(&error.to_string()) {
        return None;
    }
    let refused = error.refresh_refused() || matches!(error, session::Error::LoginRequired(_));
    refused.then(|| Refused {
        expired: error.teams_session_expired(),
        teams_asks: error.teams_asks_for_sign_in(),
    })
}

async fn start_with_retry<T, E, F, S>(
    mut start: S,
    starts: &Starts,
    refused: impl Fn(&E) -> Option<Refused>,
    steps: &[Duration],
    steady: Duration,
) -> T
where
    T: Send + 'static,
    E: std::fmt::Display + Send + 'static,
    F: Future<Output = Result<T, E>> + Send + 'static,
    S: FnMut() -> F,
{
    let mut last_failure = String::new();
    let mut failures = 0usize;
    loop {
        starts.begin();
        let (failure, refusal) = match tokio::spawn(start()).await {
            Ok(Ok(started)) => return started,
            Ok(Err(error)) => (error.to_string(), refused(&error)),
            Err(join_error) => (format!("start task panicked: {join_error}"), None),
        };
        starts.failed(refusal);
        if session::is_consumer_token_refused(&failure) {
            log::info!("calls: not started, personal account");
            std::future::pending::<()>().await;
        }
        let delay = steps.get(failures).copied().unwrap_or(steady);
        failures += 1;
        if failure != last_failure {
            log::warn!(
                "calls: engine start failed, retrying in {}s: {failure}",
                delay.as_secs()
            );
            last_failure = failure;
        }
        tokio::select! {
            _ = tokio::time::sleep(delay) => {}
            _ = starts.wake.notified() => {}
        }
    }
}

async fn start_engine(
    transport: Arc<dyn Transport>,
    sessions: Arc<OnceCell<(Session, Session)>>,
) -> calling::Result<(
    CallEngine,
    tokio::sync::mpsc::UnboundedReceiver<EngineEvent>,
)> {
    let (session, poll_session) = sessions
        .get_or_try_init(|| async move {
            let session =
                Session::with_transport(transport.clone(), SessionConfig::for_app()).await?;
            let poll_session = Session::with_transport(transport, SessionConfig::for_app()).await?;
            Ok::<_, calling::Error>((session, poll_session))
        })
        .await?
        .clone();
    let config = EngineConfig {
        ringable: true,
        // The app sends the saved background at every call start (Rusty Teams does the same),
        // so the camera stays covered until a chosen background is ready.
        wait_for_background: true,
        ..EngineConfig::default()
    };
    CallEngine::start(session, poll_session, config).await
}

/// Asks for a new start right away and goes by that one: an earlier refusal may be out of date,
/// for example just after a sign-in. A refusal that asks for a sign-in ends the wait at once; an
/// expired session first gets Rusty Teams' time to renew.
async fn wait_until_ready<T: Clone>(
    mut ready: watch::Receiver<Option<T>>,
    starts: &Starts,
    timeout: Duration,
) -> Result<T, NotReady> {
    let mut states = starts.state.subscribe();
    let begun = states.borrow().begun;
    starts.wake.notify_one();
    tokio::select! {
        biased;
        value = ready.wait_for(Option::is_some) => value
            .ok()
            .and_then(|value| value.clone())
            .ok_or(NotReady::Unreachable),
        _ = states.wait_for(|state| state.failed > begun && state.sign_in) => {
            Err(NotReady::SignInNeeded)
        }
        _ = tokio::time::sleep(timeout) => {
            let state = *starts.state.borrow();
            Err(if state.failed > begun && state.refused.is_some() {
                NotReady::SignInNeeded
            } else {
                NotReady::Unreachable
            })
        }
    }
}

/// A call placed before the engine is up waits for it; a hangup meanwhile cancels it.
async fn queue_outgoing(
    ready: watch::Receiver<Option<CallEngine>>,
    starts: &Starts,
    timeout: Duration,
    spec: CallSpec,
    options: StartOptions,
    mut control: CallControl,
) {
    let ended = |reason| CallUpdate::State(CallState::Ended { reason });
    match control
        .until_hangup(wait_until_ready(ready, starts, timeout))
        .await
    {
        Err(_) => control.send(ended(EndReason::Cancelled)),
        Ok(Err(reason)) => control.send(ended(EndReason::Failed(reason.text()))),
        Ok(Ok(engine)) => engine.start_call_on(spec, options.concurrent, options.camera, control),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_queued_call_fails_with_the_teams_text_when_the_engine_never_starts() {
        let (sender, receiver) = watch::channel(None);
        let (mut handle, control) = call_channel();
        let queued = tokio::spawn(async move {
            queue_outgoing(
                receiver,
                &Starts::default(),
                Duration::from_secs(1),
                CallSpec::Echo,
                StartOptions::default(),
                control,
            )
            .await
        });
        tokio::time::advance(Duration::from_secs(2)).await;
        queued.await.expect("queued call");
        drop(sender);
        assert_eq!(
            handle.updates.recv().await,
            Some(CallUpdate::State(CallState::Ended {
                reason: EndReason::Failed(not_ready())
            }))
        );
    }

    #[tokio::test]
    async fn a_hangup_cancels_a_queued_call() {
        let (_sender, receiver) = watch::channel(None);
        let (mut handle, control) = call_channel();
        let queued = tokio::spawn(async move {
            queue_outgoing(
                receiver,
                &Starts::default(),
                Duration::from_secs(30),
                CallSpec::Echo,
                StartOptions::default(),
                control,
            )
            .await
        });
        handle
            .commands
            .send(calling::CallCommand::Hangup)
            .expect("send hangup");
        queued.await.expect("queued call");
        assert_eq!(
            handle.updates.recv().await,
            Some(CallUpdate::State(CallState::Ended {
                reason: EndReason::Cancelled
            }))
        );
    }

    const REFUSED: Refused = Refused {
        expired: false,
        teams_asks: true,
    };
    const EXPIRED: Refused = Refused {
        expired: true,
        teams_asks: true,
    };

    /// Runs starts that end as `outcomes` says, one each 10 s, then start for good. Returns how
    /// a call that comes after `pause` ends, and how long it waited (Rusty Teams' test).
    async fn call_during(
        outcomes: Vec<Option<Refused>>,
        pause: Duration,
    ) -> (Result<u32, NotReady>, Duration) {
        let starts = Arc::new(Starts::default());
        let (engine, ready) = watch::channel(None);
        let running = starts.clone();
        let retries = tokio::spawn(async move {
            let mut left = outcomes.into_iter();
            let started = start_with_retry(
                move || {
                    let outcome = left.next();
                    async move {
                        match outcome {
                            Some(refused) => Err(format!("{refused:?}")),
                            None => Ok(7),
                        }
                    }
                },
                &running,
                |failure: &String| match failure.as_str() {
                    text if text == format!("{:?}", Some(REFUSED)) => Some(REFUSED),
                    text if text == format!("{:?}", Some(EXPIRED)) => Some(EXPIRED),
                    _ => None,
                },
                &[],
                START_RETRY_STEADY,
            )
            .await;
            engine.send_replace(Some(started));
            engine.closed().await;
        });
        tokio::time::sleep(pause).await;
        let since = Instant::now();
        let outcome = wait_until_ready(ready, &starts, READY_WAIT).await;
        let waited = since.elapsed();
        retries.abort();
        (outcome, waited)
    }

    #[tokio::test(start_paused = true)]
    async fn a_refused_session_ends_the_wait_at_the_next_start() {
        let (outcome, waited) = call_during(vec![Some(REFUSED); 50], Duration::from_secs(1)).await;
        assert_eq!(outcome, Err(NotReady::SignInNeeded));
        assert!(waited < Duration::from_secs(1), "{waited:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_call_right_after_the_sign_in_starts() {
        let (outcome, waited) = call_during(vec![Some(REFUSED)], Duration::from_secs(1)).await;
        assert_eq!(outcome, Ok(7));
        assert!(waited < Duration::from_secs(1), "{waited:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn an_expired_session_gets_time_to_renew() {
        let second = Duration::from_secs(1);
        let (outcome, waited) = call_during(vec![Some(EXPIRED); 3], second).await;
        assert_eq!(outcome, Ok(7));
        assert!(waited >= Duration::from_secs(10), "{waited:?}");

        // Still refused at the end of the wait: the connection is not to blame.
        let (outcome, waited) = call_during(vec![Some(EXPIRED); 50], second).await;
        assert_eq!(outcome, Err(NotReady::SignInNeeded));
        assert_eq!(waited, READY_WAIT);

        // Teams had its time to renew before the call.
        let (outcome, waited) = call_during(
            vec![Some(EXPIRED); 50],
            crate::backend::RENEWAL_WAIT + second,
        )
        .await;
        assert_eq!(outcome, Err(NotReady::SignInNeeded));
        assert!(waited < second, "{waited:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_start_that_hangs_after_the_sign_in_does_not_ask_for_it_again() {
        let starts = Starts::default();
        let (_engine, ready) = watch::channel(None::<u32>);
        starts.begin();
        starts.failed(Some(REFUSED));
        starts.begin();
        assert_eq!(
            wait_until_ready(ready, &starts, READY_WAIT).await,
            Err(NotReady::Unreachable)
        );
    }

    #[test]
    fn a_refusal_by_microsoft_restarts_the_time_to_renew() {
        let starts = Starts::default();
        let sign_in = |refused| {
            starts.failed(refused);
            let state = *starts.state.borrow();
            (state.sign_in, state.expired_since.is_some())
        };
        assert_eq!(sign_in(Some(EXPIRED)), (false, true));
        assert_eq!(sign_in(None), (false, true));
        assert_eq!(sign_in(Some(REFUSED)), (true, false));
    }

    #[tokio::test(start_paused = true)]
    async fn another_failure_still_blames_the_connection() {
        let (outcome, waited) = call_during(vec![None; 50], Duration::from_secs(1)).await;
        assert_eq!(outcome, Err(NotReady::Unreachable));
        assert_eq!(waited, READY_WAIT);
    }

    #[test]
    fn only_a_refused_session_asks_for_a_sign_in() {
        let no_token = |detail: &str| session::Error::NoFreshToken {
            scope: "graph".into(),
            detail: detail.into(),
        };
        let asks = "(token refresh failed in teams: interaction_required: Teams web asks to sign in again)";
        assert_eq!(
            start_refused(&calling::Error::Session(no_token(asks))),
            Some(EXPIRED)
        );
        assert_eq!(
            start_refused(&calling::Error::Realtime(chatsvc::Error::Session(
                no_token("(token refresh failed in teams: invalid_grant)")
            ))),
            Some(Refused {
                expired: false,
                teams_asks: false,
            })
        );
        let personal = session::Error::LoginRequired("AADSTS9002332".into());
        assert_eq!(start_refused(&calling::Error::Session(personal)), None);
        assert_eq!(start_refused(&calling::Error::Session(no_token(""))), None);
        assert_eq!(
            start_refused(&calling::Error::Callback("no status".into())),
            None
        );
    }
}
