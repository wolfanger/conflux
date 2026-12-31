//! Call tones: Teams' own ringtone, ringback and call-ended tones, downloaded once from the
//! Teams CDN like the Teams client does and kept in the cache folder. Until they are there, and
//! in the demo (which downloads nothing), the freedesktop phone sounds stand in. GStreamer plays
//! them on the speaker chosen for calls.

use std::path::{Path, PathBuf};

use calling::DeviceChoice;
use chatsvc::sounds::{CallTone, Ringtone};
use gst::prelude::*;
use gtk::glib;

use super::ringer::SecondRinger;

const FREEDESKTOP: &str = "/usr/share/sounds/freedesktop/stereo";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// An incoming call.
    Ringtone,
    /// An outgoing call rings at the other end.
    Ringback,
    CallEnded,
    /// The meeting's timer reached zero.
    TimerOver,
}

impl Tone {
    const ALL: [Tone; 4] = [
        Tone::Ringtone,
        Tone::Ringback,
        Tone::CallEnded,
        Tone::TimerOver,
    ];

    fn teams_file(self) -> &'static str {
        match self {
            Tone::Ringtone => Ringtone::Ring.file_name(),
            Tone::Ringback => CallTone::OutgoingRinging.file_name(),
            Tone::CallEnded => CallTone::CallEnded.file_name(),
            Tone::TimerOver => CallTone::MeetingReminder.file_name(),
        }
    }

    fn fallback(self) -> Option<&'static str> {
        match self {
            Tone::Ringtone => Some("phone-incoming-call.oga"),
            Tone::Ringback => Some("phone-outgoing-calling.oga"),
            Tone::CallEnded => None,
            Tone::TimerOver => Some("complete.oga"),
        }
    }

    fn looped(self) -> bool {
        matches!(self, Tone::Ringtone | Tone::Ringback)
    }

    fn path(self) -> Option<PathBuf> {
        let cached = cache_dir().join(self.teams_file());
        if cached.is_file() {
            return Some(cached);
        }
        self.fallback()
            .map(|name| Path::new(FREEDESKTOP).join(name))
            .filter(|path| path.is_file())
    }
}

fn cache_dir() -> PathBuf {
    glib::user_cache_dir().join(crate::PROJECT).join("sounds")
}

fn is_mp3(bytes: &[u8]) -> bool {
    bytes.starts_with(b"ID3") || matches!(bytes, [0xFF, second, ..] if second & 0xE0 == 0xE0)
}

/// False when GStreamer is missing: calls then work without tones.
pub fn init() -> bool {
    match gst::init() {
        Ok(()) => true,
        Err(error) => {
            log::warn!("no call tones, GStreamer did not start: {error}");
            false
        }
    }
}

/// Downloads the Teams tones that are not cached yet.
pub fn prefetch() {
    crate::runtime::spawn(async {
        let directory = cache_dir();
        let client = reqwest::Client::new();
        for tone in Tone::ALL {
            let path = directory.join(tone.teams_file());
            if path.is_file() {
                continue;
            }
            let url = format!(
                "{}{}",
                chatsvc::teams_cdn::SOUND_BASE_URL,
                tone.teams_file()
            );
            let response = client
                .get(&url)
                .send()
                .await
                .and_then(reqwest::Response::error_for_status);
            let bytes = match response {
                Ok(response) => response.bytes().await,
                Err(error) => Err(error),
            };
            match bytes {
                Ok(bytes) if is_mp3(&bytes) => {
                    if let Err(error) = write_atomically(&path, &bytes) {
                        log::warn!("could not cache {}: {error}", tone.teams_file());
                    }
                }
                Ok(_) => log::warn!("{} is not an MP3 file", tone.teams_file()),
                Err(error) => log::info!("could not fetch {}: {error}", tone.teams_file()),
            }
        }
    });
}

fn write_atomically(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let partial = path.with_extension("part");
    std::fs::write(&partial, bytes)?;
    std::fs::rename(&partial, path)
}

const KEY_FIELDS: [&str; 3] = ["node.name", "device.name", "sink.name"];

/// A sink's Pulse/PipeWire names, one of which WebRTC lists as the device key.
fn device_keys(device: &gst::Device) -> Vec<String> {
    device.properties().map_or_else(Vec::new, |properties| {
        KEY_FIELDS
            .iter()
            .filter_map(|field| properties.get::<String>(*field).ok())
            .collect()
    })
}

/// The sink for a call speaker: the device key is the Pulse/PipeWire sink name or its
/// description, as WebRTC lists them.
fn sink_for(key: &str) -> Option<gst::Element> {
    let monitor = gst::DeviceMonitor::new();
    monitor.add_filter(Some("Audio/Sink"), None);
    if monitor.start().is_ok() {
        let found = monitor.devices().into_iter().find(|device| {
            device.display_name() == key
                || device.properties().is_some_and(|properties| {
                    KEY_FIELDS
                        .iter()
                        .any(|field| properties.get::<&str>(*field).ok() == Some(key))
                })
        });
        monitor.stop();
        if let Some(element) = found.and_then(|device| device.create_element(None).ok()) {
            return Some(element);
        }
    }
    gst::ElementFactory::make("pulsesink")
        .property("device", key)
        .build()
        .ok()
}

/// The secondary ringer's device when it is connected and not the speaker the call plays on.
/// Blocks while the device monitor starts.
fn second_ringer_device(ringer: &SecondRinger, output: &DeviceChoice) -> Option<gst::Device> {
    let monitor = gst::DeviceMonitor::new();
    monitor.add_filter(Some("Audio/Sink"), None);
    monitor.start().ok()?;
    let found = ringer.find_in(monitor.devices(), |device| SecondRinger {
        id: device_keys(device)
            .into_iter()
            .find(|key| *key == ringer.id)
            .unwrap_or_default(),
        name: device.display_name().to_string(),
    });
    monitor.stop();
    let Some(device) = found else {
        log::info!("secondary ringer is not connected");
        return None;
    };
    let is_default = device
        .properties()
        .is_some_and(|properties| properties.get::<bool>("is-default").unwrap_or(false));
    if *output == DeviceChoice::SystemDefault && is_default {
        return None;
    }
    Some(device)
}

/// A playing tone. It stops when dropped.
pub struct Player {
    playbin: gst::Element,
    _watch: gst::bus::BusWatchGuard,
}

impl Player {
    pub fn play(tone: Tone, output: &DeviceChoice) -> Option<Player> {
        if !gst::INITIALIZED.load(std::sync::atomic::Ordering::SeqCst) {
            return None;
        }
        let custom = match output {
            DeviceChoice::Device(key) => sink_for(key),
            DeviceChoice::SystemDefault => None,
        };
        let fall_back = custom.is_some();
        Self::start(tone, custom, fall_back)
    }

    /// The ringtone on the secondary ringer too, as Rusty Teams' `play_second_ring`: nothing
    /// plays when the call speaker is that device, or when it is not connected. The device is
    /// looked up off the main thread, as a device monitor can take a while to start; `ringing`
    /// gets the player once it is found, and the first ringtone does not wait for it.
    pub fn ring_also(
        ringer: SecondRinger,
        output: DeviceChoice,
        ringing: impl FnOnce(Player) + 'static,
    ) {
        if !gst::INITIALIZED.load(std::sync::atomic::Ordering::SeqCst)
            || !ringer.apart_from(&output)
        {
            return;
        }
        glib::spawn_future_local(async move {
            let found = gtk::gio::spawn_blocking(move || second_ringer_device(&ringer, &output))
                .await
                .ok()
                .flatten();
            if let Some(player) = found.and_then(|device| {
                Self::start(Tone::Ringtone, device.create_element(None).ok(), false)
            }) {
                ringing(player);
            }
        });
    }

    /// `fall_back`: the chosen speaker failing plays on the default one instead.
    fn start(tone: Tone, sink: Option<gst::Element>, fall_back: bool) -> Option<Player> {
        let path = tone.path()?;
        let uri = glib::filename_to_uri(&path, None).ok()?;
        let playbin = gst::ElementFactory::make("playbin")
            .property("uri", uri.as_str())
            .build()
            .ok()?;
        if let Some(sink) = sink {
            playbin.set_property("audio-sink", &sink);
        }
        let bus = playbin.bus()?;
        let weak = playbin.downgrade();
        let looped = tone.looped();
        let retried = std::cell::Cell::new(!fall_back);
        let watch = bus
            .add_watch_local(move |_, message| {
                let Some(playbin) = weak.upgrade() else {
                    return glib::ControlFlow::Break;
                };
                match message.view() {
                    gst::MessageView::Eos(_) if looped => {
                        let _ = playbin.seek_simple(gst::SeekFlags::FLUSH, gst::ClockTime::ZERO);
                    }
                    gst::MessageView::Eos(_) => {
                        let _ = playbin.set_state(gst::State::Null);
                    }
                    gst::MessageView::Error(error) => {
                        log::warn!("call tone: {}", error.error());
                        let _ = playbin.set_state(gst::State::Null);
                        // The chosen speaker is gone: play on the default one instead.
                        if !retried.replace(true) {
                            playbin.set_property("audio-sink", None::<gst::Element>);
                            let _ = playbin.set_state(gst::State::Playing);
                        }
                    }
                    _ => {}
                }
                glib::ControlFlow::Continue
            })
            .ok()?;
        playbin.set_state(gst::State::Playing).ok()?;
        Some(Player {
            playbin,
            _watch: watch,
        })
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        let _ = self.playbin.set_state(gst::State::Null);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mp3_files_are_recognised_by_their_header() {
        assert!(is_mp3(b"ID3\x04rest"));
        assert!(is_mp3(&[0xFF, 0xFB, 0x90]));
        assert!(!is_mp3(b"<html>"));
        assert!(!is_mp3(&[]));
    }

    /// Finds the sink for a speaker named like WebRTC names it. Plays nothing.
    /// `TONE_SINK="<speaker name>" cargo test -p conflux sink_lookup -- --ignored`
    #[test]
    #[ignore = "needs a sound server and TONE_SINK"]
    fn sink_lookup_finds_the_speaker_by_its_name() {
        gst::init().expect("gstreamer");
        let name = std::env::var("TONE_SINK").expect("TONE_SINK");
        let sink = sink_for(&name).expect("a sink");
        let factory = sink.factory().map(|factory| factory.name().to_string());
        println!("{name} -> {factory:?}");
        assert_ne!(
            factory.as_deref(),
            Some("pulsesink"),
            "found by the device monitor"
        );
    }

    #[test]
    fn the_download_client_builds_without_a_crypto_setup_step() {
        reqwest::Client::builder().build().expect("client");
    }

    #[test]
    fn tones_use_the_teams_files() {
        assert_eq!(Tone::Ringtone.teams_file(), "ring.mp3");
        assert_eq!(Tone::Ringback.teams_file(), "Teams_Call_Ringing.mp3");
        assert_eq!(Tone::CallEnded.teams_file(), "Teams_Call_Ended.mp3");
        assert!(Tone::Ringtone.looped() && !Tone::CallEnded.looped());
    }
}
