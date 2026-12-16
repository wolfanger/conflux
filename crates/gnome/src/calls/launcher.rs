//! The Teams call engine for a signed-in account. Follows the Rusty Teams `CallLauncher`
//! (`crates/app-state/src/call/launcher.rs`): the engine starts once the Teams session works,
//! retries when it cannot register, and a call placed before it is ready waits for it.

use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use calling::{
    AcceptMode, CallControl, CallEngine, CallHandle, CallSpec, CallState, CallUpdate, DeviceChoice,
    EndReason, EngineConfig, EngineEvent, MicSettings, call_channel,
};
use session::{Session, SessionConfig, Transport};
use tokio::sync::{OnceCell, watch};

use crate::backend::{Event, EventSender};

const START_RETRY_STEPS: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(5),
];
const START_RETRY_STEADY: Duration = Duration::from_secs(10);
const READY_WAIT: Duration = Duration::from_secs(30);
const STOP_WAIT: Duration = Duration::from_secs(3);
/// Teams' text when the call service cannot be reached.
pub const NOT_READY: &str =
    "Could not reach the Teams calling service. Check your connection and try again.";

pub struct Launcher {
    engine: watch::Sender<Option<CallEngine>>,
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
                crate::runtime::spawn(queue_outgoing(
                    self.engine.subscribe(),
                    READY_WAIT,
                    spec,
                    options,
                    control,
                ));
            }
        }
        handle
    }

    /// Looks up a meeting from its meeting ID and passcode (`meetingCode`, `passcode`).
    pub async fn resolve_meeting(
        &self,
        meeting_data: serde_json::Value,
    ) -> Result<calling::MeetingTarget, String> {
        let engine = wait_until_ready(self.engine.subscribe(), READY_WAIT)
            .await
            .ok_or_else(|| NOT_READY.to_owned())?;
        engine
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
        let session = wait_until_ready(self.engine.subscribe(), READY_WAIT)
            .await?
            .session();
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
        let session = wait_until_ready(self.engine.subscribe(), READY_WAIT)
            .await?
            .session();
        cache.ensure_image(&session, image).await.ok()
    }

    /// The running meeting of a meeting chat, if there is one.
    pub async fn live_meeting(&self, thread_id: &str) -> Option<calling::meeting::LiveMeeting> {
        let session = self.engine()?.session();
        calling::meeting::fetch_live_meeting(&session, thread_id)
            .await
            .ok()
            .flatten()
    }

    pub async fn accept_ring(&self, ring_id: u64, mode: AcceptMode) -> Option<CallHandle> {
        let engine = wait_until_ready(self.engine.subscribe(), READY_WAIT).await?;
        engine.accept_ring(ring_id, mode).await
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

async fn start_with_retry<T, E, F, S>(mut start: S, steps: &[Duration], steady: Duration) -> T
where
    T: Send + 'static,
    E: std::fmt::Display + Send + 'static,
    F: Future<Output = Result<T, E>> + Send + 'static,
    S: FnMut() -> F,
{
    let mut last_failure = String::new();
    let mut failures = 0usize;
    loop {
        let failure = match tokio::spawn(start()).await {
            Ok(Ok(started)) => return started,
            Ok(Err(error)) => error.to_string(),
            Err(join_error) => format!("start task panicked: {join_error}"),
        };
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
        tokio::time::sleep(delay).await;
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

async fn wait_until_ready<T: Clone>(
    mut receiver: watch::Receiver<Option<T>>,
    timeout: Duration,
) -> Option<T> {
    let ready = tokio::time::timeout(timeout, receiver.wait_for(Option::is_some))
        .await
        .ok()?
        .ok()?;
    ready.clone()
}

/// A call placed before the engine is up waits for it; a hangup meanwhile cancels it.
async fn queue_outgoing(
    ready: watch::Receiver<Option<CallEngine>>,
    timeout: Duration,
    spec: CallSpec,
    options: StartOptions,
    mut control: CallControl,
) {
    let ended = |reason| CallUpdate::State(CallState::Ended { reason });
    match control.until_hangup(wait_until_ready(ready, timeout)).await {
        Err(_) => control.send(ended(EndReason::Cancelled)),
        Ok(None) => control.send(ended(EndReason::Failed(NOT_READY.to_owned()))),
        Ok(Some(engine)) => engine.start_call_on(spec, options.concurrent, options.camera, control),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_queued_call_fails_with_the_teams_text_when_the_engine_never_starts() {
        let (sender, receiver) = watch::channel(None);
        let (mut handle, control) = call_channel();
        let queued = tokio::spawn(queue_outgoing(
            receiver,
            Duration::from_secs(1),
            CallSpec::Echo,
            StartOptions::default(),
            control,
        ));
        tokio::time::advance(Duration::from_secs(2)).await;
        queued.await.expect("queued call");
        drop(sender);
        assert_eq!(
            handle.updates.recv().await,
            Some(CallUpdate::State(CallState::Ended {
                reason: EndReason::Failed(NOT_READY.to_owned())
            }))
        );
    }

    #[tokio::test]
    async fn a_hangup_cancels_a_queued_call() {
        let (_sender, receiver) = watch::channel(None);
        let (mut handle, control) = call_channel();
        let queued = tokio::spawn(queue_outgoing(
            receiver,
            Duration::from_secs(30),
            CallSpec::Echo,
            StartOptions::default(),
            control,
        ));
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
}
