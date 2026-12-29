//! Call health, as Rusty Teams shows it (`crates/app/src/views/call_health.rs`, rules and texts
//! from `crates/app-call-model/src/health.rs`, strings `calls.health.*` and `calls.model.*` in
//! `crates/app-base/locales/en.yml`): signal bars and a shield in the call's header once the
//! engine measured the network, a popover with the figures, and a banner while the network is
//! unstable. The engine sends a measurement every two seconds and decides the level itself
//! (`calling::health::QualityTracker`: poor after five seconds of 5 % loss, 400 ms round trip or
//! 30 ms jitter, bad after five seconds of 10 % loss or 500 ms, one step better after ten good
//! seconds). Rusty's second banner says the computer is overloaded and offers to turn off video
//! effects, while a background is on (`calls::effects::effects_on`).

use crate::format::decimal;
use crate::i18n::{gettext, pgettext, tr};
use adw::prelude::*;
use calling::{CallHealth, HealthSample, MediaPath, NetworkLevel};

pub fn title() -> String {
    gettext("Call health")
}

fn network() -> String {
    gettext("Network")
}

fn encryption() -> String {
    gettext("Encryption")
}

fn quality() -> String {
    gettext("Quality")
}

fn secured() -> String {
    gettext("Secured by Teams encryption")
}

fn network_banner() -> String {
    gettext("Your network is unstable. Turning off incoming video may help.")
}

fn turn_off_incoming() -> String {
    gettext("Turn Off Incoming Video")
}

fn cpu_banner() -> String {
    gettext("Your computer is overloaded. Turning off video effects may help.")
}

fn turn_off_effects() -> String {
    gettext("Turn Off Effects")
}

pub fn turn_on_incoming() -> String {
    gettext("Turn On Incoming Video")
}

fn close() -> String {
    gettext("Close")
}

/// The heights of the three signal bars, in pixels, as in Rusty Teams.
const BAR_HEIGHTS: [i32; 3] = [6, 10, 14];
const POPOVER_WIDTH: i32 = 320;

/// Rusty Teams' two banners: an unstable network, an overloaded computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HealthBanner {
    Network,
    Cpu,
}

/// The last measurement and the banners' state, as Rusty Teams' `HealthState`.
#[derive(Debug, Clone)]
pub struct HealthState {
    pub latest: Option<CallHealth>,
    /// You see the others' video: turned off from the banner, on again from the More menu.
    pub incoming_video: bool,
    banner_closed: bool,
    cpu_closed: bool,
}

impl Default for HealthState {
    fn default() -> Self {
        HealthState {
            latest: None,
            incoming_video: true,
            banner_closed: false,
            cpu_closed: false,
        }
    }
}

impl HealthState {
    /// A closed banner comes back once the network was good again and turns bad another time.
    pub fn apply(&mut self, health: CallHealth) {
        if health.level == NetworkLevel::Good {
            self.banner_closed = false;
        }
        if !health.cpu_limited {
            self.cpu_closed = false;
        }
        self.latest = Some(health);
    }

    pub fn level(&self) -> NetworkLevel {
        self.latest
            .as_ref()
            .map_or(NetworkLevel::Good, |health| health.level)
    }

    /// "Your network is unstable": while the network is poor or bad, incoming video is on and
    /// you did not close the banner. Else "Your computer is overloaded" while the engine says
    /// the computer holds the video back and effects are on; each banner closes on its own.
    pub fn banner(&self, effects_on: bool) -> Option<HealthBanner> {
        let health = self.latest.as_ref()?;
        if health.level != NetworkLevel::Good && self.incoming_video && !self.banner_closed {
            Some(HealthBanner::Network)
        } else if health.cpu_limited && effects_on && !self.cpu_closed {
            Some(HealthBanner::Cpu)
        } else {
            None
        }
    }

    pub fn close_banner(&mut self, banner: HealthBanner) {
        match banner {
            HealthBanner::Network => self.banner_closed = true,
            HealthBanner::Cpu => self.cpu_closed = true,
        }
    }
}

pub fn level_text(level: NetworkLevel) -> String {
    match level {
        // Translators: also in "Call health: {level}".
        NetworkLevel::Good => pgettext("call health", "Good"),
        // Translators: also in "Call health: {level}".
        NetworkLevel::Poor => pgettext("call health", "Poor"),
        // Translators: also in "Call health: {level}".
        NetworkLevel::Bad => pgettext("call health", "Bad"),
    }
}

fn rate_text(kilobits_per_second: f64) -> String {
    if kilobits_per_second >= 1000. {
        tr!(
            "{rate} Mbps",
            rate = decimal(format!("{:.1}", kilobits_per_second / 1000.)),
        )
    } else {
        tr!("{rate} kbps", rate = format!("{kilobits_per_second:.0}"))
    }
}

/// The network figures under Quality, in Rusty Teams' order.
pub fn network_rows(sample: &HealthSample) -> [(String, String); 5] {
    let milliseconds = |value: f64| tr!("{value} ms", value = format!("{value:.0}"));
    [
        (
            gettext("Packet loss"),
            tr!(
                "{percent}%",
                percent = decimal(format!("{:.1}", sample.loss_percent)),
            ),
        ),
        (gettext("Round trip"), milliseconds(sample.round_trip_ms)),
        (gettext("Jitter"), milliseconds(sample.jitter_ms)),
        (pgettext("data rate", "Sent"), rate_text(sample.sent_kbps)),
        (
            pgettext("data rate", "Received"),
            rate_text(sample.received_kbps),
        ),
    ]
}

pub fn transport_text(health: &CallHealth) -> String {
    match health.transport.srtp_cipher.as_str() {
        "" => gettext("Transport: DTLS-SRTP"),
        cipher => tr!("Transport: DTLS-SRTP ({cipher})", cipher = cipher),
    }
}

/// Whether the media goes straight to the other person or through Teams' media server; nothing
/// while the engine does not know yet.
pub fn media_text(health: &CallHealth, peer_name: &str) -> Option<String> {
    match health.path {
        MediaPath::Direct => Some(tr!("Media: direct to {name}", name = peer_name)),
        MediaPath::Mixer => Some(gettext("Media: via Microsoft media server")),
        MediaPath::Pending => None,
    }
}

fn level_class(level: NetworkLevel) -> &'static str {
    match level {
        NetworkLevel::Good => "good",
        NetworkLevel::Poor => "poor",
        NetworkLevel::Bad => "bad",
    }
}

fn lit_bars(level: NetworkLevel) -> usize {
    match level {
        NetworkLevel::Good => BAR_HEIGHTS.len(),
        NetworkLevel::Poor => 2,
        NetworkLevel::Bad => 1,
    }
}

/// The header button with its popover, and the banner under the header.
pub struct HealthView {
    pub button: gtk::MenuButton,
    bars: gtk::Box,
    bar_widgets: Vec<gtk::Box>,
    quality: gtk::Label,
    values: Vec<gtk::Label>,
    encryption: adw::ActionRow,
    pub banner: gtk::Box,
    banner_text: gtk::Label,
    banner_action: gtk::Button,
    banner_action_text: gtk::Label,
}

fn value_row(group: &adw::PreferencesGroup, title: &str) -> gtk::Label {
    let value = gtk::Label::builder()
        .css_classes(["numeric"])
        .selectable(true)
        .build();
    let row = adw::ActionRow::builder().title(title).build();
    row.add_suffix(&value);
    group.add(&row);
    value
}

impl HealthView {
    pub fn new() -> HealthView {
        let bars = gtk::Box::builder()
            .spacing(2)
            .valign(gtk::Align::Center)
            .css_classes(["health-bars"])
            .build();
        let bar_widgets: Vec<gtk::Box> = BAR_HEIGHTS
            .iter()
            .map(|height| {
                let bar = gtk::Box::builder()
                    .height_request(*height)
                    .valign(gtk::Align::End)
                    .build();
                bars.append(&bar);
                bar
            })
            .collect();
        let content = gtk::Box::builder().spacing(6).build();
        content.append(&bars);
        content.append(&gtk::Image::from_icon_name("security-high-symbolic"));

        let network = adw::PreferencesGroup::builder().title(network()).build();
        let quality = value_row(&network, &quality());
        let values = network_rows(&HealthSample::default())
            .iter()
            .map(|(title, _)| value_row(&network, title))
            .collect();
        let security = adw::PreferencesGroup::builder().title(encryption()).build();
        let encryption = adw::ActionRow::builder()
            .title(secured())
            .subtitle_lines(0)
            .subtitle_selectable(true)
            .build();
        encryption.add_prefix(&gtk::Image::from_icon_name("security-high-symbolic"));
        security.add(&encryption);
        let body = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(18)
            .width_request(POPOVER_WIDTH)
            .margin_top(6)
            .margin_bottom(6)
            .margin_start(6)
            .margin_end(6)
            .build();
        body.append(
            &gtk::Label::builder()
                .label(title())
                .xalign(0.0)
                .css_classes(["title-4"])
                .build(),
        );
        body.append(&network);
        body.append(&security);
        let popover = gtk::Popover::builder().child(&body).build();
        let button = gtk::MenuButton::builder()
            .child(&content)
            .popover(&popover)
            .tooltip_text(title())
            .visible(false)
            .build();

        let banner = gtk::Box::builder()
            .spacing(12)
            .visible(false)
            .css_classes(["call-health-banner"])
            .build();
        let banner_text = gtk::Label::builder()
            .label(network_banner())
            .wrap(true)
            .xalign(0.0)
            .hexpand(true)
            .build();
        banner.append(&banner_text);
        // Wraps in a narrow window, as the text beside it.
        let banner_action_text = gtk::Label::builder()
            .label(turn_off_incoming())
            .wrap(true)
            .justify(gtk::Justification::Center)
            .build();
        let banner_action = gtk::Button::builder()
            .child(&banner_action_text)
            .css_classes(["text-button"])
            .valign(gtk::Align::Center)
            .action_name("call.incoming-video")
            .action_target(&false.to_variant())
            .build();
        banner.append(&banner_action);
        banner.append(
            &gtk::Button::builder()
                .icon_name("window-close-symbolic")
                .tooltip_text(close())
                .valign(gtk::Align::Center)
                .action_name("call.close-health-banner")
                .css_classes(["flat", "circular"])
                .build(),
        );
        HealthView {
            button,
            bars,
            bar_widgets,
            quality,
            values,
            encryption,
            banner,
            banner_text,
            banner_action,
            banner_action_text,
        }
    }

    /// Shows the latest measurement: the button appears with the first one, as in Rusty Teams.
    pub fn refresh(&self, state: &HealthState, effects_on: bool, peer_name: &str) {
        let banner = state.banner(effects_on);
        self.banner.set_visible(banner.is_some());
        if let Some(banner) = banner {
            let cpu = banner == HealthBanner::Cpu;
            self.banner_text
                .set_label(&if cpu { cpu_banner() } else { network_banner() });
            self.banner_action_text.set_label(&if cpu {
                turn_off_effects()
            } else {
                turn_off_incoming()
            });
            if cpu {
                self.banner_action
                    .set_detailed_action_name("call.turn-off-effects");
            } else {
                self.banner_action
                    .set_detailed_action_name("call.incoming-video(false)");
            }
        }
        let Some(health) = &state.latest else {
            self.button.set_visible(false);
            return;
        };
        self.button.set_visible(true);
        let level = state.level();
        self.bars
            .set_css_classes(&["health-bars", level_class(level)]);
        for (index, bar) in self.bar_widgets.iter().enumerate() {
            bar.set_css_classes(if index < lit_bars(level) {
                &[]
            } else {
                &["off"]
            });
        }
        self.button
            .update_property(&[gtk::accessible::Property::Label(&tr!(
                "Call health: {level}",
                level = level_text(level),
            ))]);
        self.quality.set_label(&level_text(level));
        for (label, (_, value)) in self.values.iter().zip(network_rows(&health.sample)) {
            label.set_label(&value);
        }
        // The subtitle is Pango markup; the peer's name is plain text.
        let peer_name = gtk::glib::markup_escape_text(peer_name);
        let lines: Vec<String> = [Some(transport_text(health)), media_text(health, &peer_name)]
            .into_iter()
            .flatten()
            .collect();
        self.encryption.set_subtitle(&lines.join("\n"));
    }
}

#[cfg(test)]
mod tests {
    use calling::TransportDetails;

    use super::*;

    fn health(level: NetworkLevel, cipher: &str, path: MediaPath) -> CallHealth {
        CallHealth {
            level,
            cpu_limited: false,
            sample: HealthSample {
                loss_percent: 7.24,
                round_trip_ms: 310.4,
                jitter_ms: 38.,
                sent_kbps: 420.,
                received_kbps: 1180.,
                ..HealthSample::default()
            },
            transport: TransportDetails {
                srtp_cipher: cipher.into(),
                ..TransportDetails::default()
            },
            path,
        }
    }

    #[test]
    fn banner_shows_while_the_network_is_poor_and_comes_back_after_good() {
        let network = Some(HealthBanner::Network);
        let mut state = HealthState::default();
        assert_eq!(state.banner(false), None);
        state.apply(health(NetworkLevel::Good, "", MediaPath::Direct));
        assert_eq!(state.banner(false), None);
        state.apply(health(NetworkLevel::Poor, "", MediaPath::Direct));
        assert_eq!(state.banner(false), network);
        state.close_banner(HealthBanner::Network);
        assert_eq!(state.banner(false), None);
        state.apply(health(NetworkLevel::Bad, "", MediaPath::Direct));
        assert_eq!(
            state.banner(false),
            None,
            "a closed banner stays closed while it is bad"
        );
        state.apply(health(NetworkLevel::Good, "", MediaPath::Direct));
        state.apply(health(NetworkLevel::Poor, "", MediaPath::Direct));
        assert_eq!(state.banner(false), network);
        state.incoming_video = false;
        assert_eq!(
            state.banner(false),
            None,
            "no banner once incoming video is off"
        );
    }

    #[test]
    fn the_cpu_banner_needs_effects_to_turn_off_and_has_its_own_close() {
        let busy = CallHealth {
            cpu_limited: true,
            ..health(NetworkLevel::Good, "", MediaPath::Direct)
        };
        let mut state = HealthState::default();
        state.apply(busy.clone());
        assert_eq!(state.banner(false), None, "nothing to turn off");
        assert_eq!(state.banner(true), Some(HealthBanner::Cpu));
        state.close_banner(HealthBanner::Cpu);
        assert_eq!(state.banner(true), None);
        state.apply(health(NetworkLevel::Good, "", MediaPath::Direct));
        state.apply(busy.clone());
        assert_eq!(
            state.banner(true),
            Some(HealthBanner::Cpu),
            "back after a calm spell"
        );
        state.apply(CallHealth {
            level: NetworkLevel::Poor,
            ..busy
        });
        assert_eq!(
            state.banner(true),
            Some(HealthBanner::Network),
            "the network banner comes first"
        );
    }

    #[test]
    fn figures_are_written_as_rusty_teams_writes_them() {
        let rows = network_rows(&health(NetworkLevel::Poor, "", MediaPath::Direct).sample);
        let values: Vec<&str> = rows.iter().map(|(_, value)| value.as_str()).collect();
        assert_eq!(values, ["7.2%", "310 ms", "38 ms", "420 kbps", "1.2 Mbps"]);
        assert_eq!(rows[0].0, "Packet loss");
        assert_eq!(rate_text(999.4), "999 kbps");
        assert_eq!(rate_text(1000.), "1.0 Mbps");
    }

    #[test]
    fn transport_and_media_lines() {
        let direct = health(NetworkLevel::Good, "AEAD_AES_128_GCM", MediaPath::Direct);
        assert_eq!(
            transport_text(&direct),
            "Transport: DTLS-SRTP (AEAD_AES_128_GCM)"
        );
        assert_eq!(
            media_text(&direct, "Megan Bowen").as_deref(),
            Some("Media: direct to Megan Bowen")
        );
        let mixer = health(NetworkLevel::Good, "", MediaPath::Mixer);
        assert_eq!(transport_text(&mixer), "Transport: DTLS-SRTP");
        assert_eq!(
            media_text(&mixer, "").as_deref(),
            Some("Media: via Microsoft media server")
        );
        assert_eq!(
            media_text(&health(NetworkLevel::Good, "", MediaPath::Pending), ""),
            None
        );
    }

    #[test]
    fn fewer_bars_light_up_as_the_network_gets_worse() {
        assert_eq!(lit_bars(NetworkLevel::Good), 3);
        assert_eq!(lit_bars(NetworkLevel::Poor), 2);
        assert_eq!(lit_bars(NetworkLevel::Bad), 1);
        assert_eq!(level_text(NetworkLevel::Poor), "Poor");
    }
}
