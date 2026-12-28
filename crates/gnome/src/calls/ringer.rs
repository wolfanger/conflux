//! The device that also rings on incoming calls, next to the call speaker, after Rusty Teams'
//! secondary ringer (`crates/ui/desktop/src/notify/second_ringer.rs`,
//! `crates/ui/state/src/call/second_ringer.rs`, #1424). Kept in the account's cache under Rusty
//! Teams' key and format.

use crate::i18n::{gettext, pgettext, tr};
use calling::{DeviceChoice, DeviceEntry};
use serde::{Deserialize, Serialize};
use store::Store;

pub const META_KEY: &str = "call_second_ringer";

/// Rusty Teams' `settings.devices.*` texts.
pub fn title() -> String {
    gettext("Secondary ringer")
}

pub fn detail() -> String {
    gettext("Also rings here when someone calls you")
}

fn none() -> String {
    pgettext("secondary ringer", "None")
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecondRinger {
    pub id: String,
    pub name: String,
}

impl SecondRinger {
    /// The device with this id, else one with this name: a system can give a device a new id.
    pub fn find_in<T>(
        &self,
        devices: impl IntoIterator<Item = T>,
        identity: impl Fn(&T) -> SecondRinger,
    ) -> Option<T> {
        let mut same_name = None;
        for device in devices {
            let SecondRinger { id, name } = identity(&device);
            if id == self.id {
                return Some(device);
            }
            if name == self.name && same_name.is_none() {
                same_name = Some(device);
            }
        }
        same_name
    }

    /// Whether it rings apart from the call speaker: nothing plays twice on the chosen speaker.
    /// The system's default speaker is checked when the ring starts.
    pub fn apart_from(&self, output: &DeviceChoice) -> bool {
        match output {
            DeviceChoice::Device(key) => *key != self.id,
            DeviceChoice::SystemDefault => true,
        }
    }
}

fn from_entry(entry: &DeviceEntry) -> Option<SecondRinger> {
    let DeviceChoice::Device(key) = &entry.choice else {
        return None;
    };
    Some(SecondRinger {
        id: key.clone(),
        name: entry.label.clone(),
    })
}

pub fn load(store: &Store) -> Option<SecondRinger> {
    let stored = store.meta(META_KEY).ok().flatten()?;
    serde_json::from_str(&stored).ok()
}

pub fn save(store: &Store, ringer: Option<&SecondRinger>) {
    let stored = ringer
        .and_then(|ringer| serde_json::to_string(ringer).ok())
        .unwrap_or_default();
    if let Err(error) = store.set_meta(META_KEY, &stored) {
        log::warn!("secondary ringer not saved: {error}");
    }
}

/// One choice of the Preferences row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RingerOption {
    pub label: String,
    pub ringer: Option<SecondRinger>,
    pub chosen: bool,
}

/// None, the connected speakers, and the chosen one also while it is not connected, as Rusty
/// Teams' `ringer_options`.
pub fn options(outputs: &[DeviceEntry], chosen: Option<SecondRinger>) -> Vec<RingerOption> {
    let connected: Vec<_> = outputs.iter().filter_map(from_entry).collect();
    let found = chosen
        .as_ref()
        .and_then(|chosen| chosen.find_in(connected.clone(), Clone::clone));
    let mut options = vec![RingerOption {
        label: none(),
        ringer: None,
        chosen: chosen.is_none(),
    }];
    options.extend(connected.into_iter().map(|ringer| RingerOption {
        label: ringer.name.clone(),
        chosen: Some(&ringer) == found.as_ref(),
        ringer: Some(ringer),
    }));
    if let Some(missing) = chosen.filter(|_| found.is_none()) {
        // No device at all means that the list is still loading.
        let label = if options.len() == 1 {
            missing.name.clone()
        } else {
            tr!("{name} (not connected)", name = missing.name)
        };
        options.push(RingerOption {
            label,
            ringer: Some(missing),
            chosen: true,
        });
    }
    options
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ringer(id: &str, name: &str) -> SecondRinger {
        SecondRinger {
            id: id.into(),
            name: name.into(),
        }
    }

    fn device(id: &str, label: &str) -> DeviceEntry {
        DeviceEntry {
            choice: DeviceChoice::Device(id.into()),
            label: label.into(),
        }
    }

    fn labels(options: &[RingerOption]) -> Vec<(&str, bool)> {
        options
            .iter()
            .map(|option| (option.label.as_str(), option.chosen))
            .collect()
    }

    #[test]
    fn it_is_found_by_id_before_name() {
        let left = ringer("left", "Monitor");
        let right = ringer("right", "Monitor");
        let speakers = ringer("speakers", "Speakers");
        let connected = [speakers.clone(), left.clone(), right.clone()];
        let found = |wanted: SecondRinger| wanted.find_in(connected.clone(), Clone::clone);
        assert_eq!(found(right.clone()), Some(right));
        assert_eq!(found(ringer("new id", "Speakers")), Some(speakers));
        assert_eq!(found(ringer("headset", "Headset")), None);
    }

    #[test]
    fn options_list_none_the_speakers_and_a_missing_choice() {
        let default = DeviceEntry {
            choice: DeviceChoice::SystemDefault,
            label: "Default device".into(),
        };
        let outputs = [
            default,
            device("hdmi", "HDMI"),
            device("usb", "USB Speaker"),
        ];
        assert_eq!(
            labels(&options(&outputs, None)),
            [("None", true), ("HDMI", false), ("USB Speaker", false)]
        );
        assert_eq!(
            labels(&options(&outputs, Some(ringer("new-id", "USB Speaker")))),
            [("None", false), ("HDMI", false), ("USB Speaker", true)]
        );
        assert_eq!(
            labels(&options(&outputs, Some(ringer("bt", "Headset")))),
            [
                ("None", false),
                ("HDMI", false),
                ("USB Speaker", false),
                ("Headset (not connected)", true)
            ]
        );
        // The list is still loading.
        assert_eq!(
            labels(&options(&[], Some(ringer("bt", "Headset")))),
            [("None", false), ("Headset", true)]
        );
    }

    #[test]
    fn it_does_not_ring_twice_on_the_call_speaker() {
        let usb = ringer("usb", "USB Speaker");
        assert!(!usb.apart_from(&DeviceChoice::Device("usb".into())));
        assert!(usb.apart_from(&DeviceChoice::Device("hdmi".into())));
        assert!(usb.apart_from(&DeviceChoice::SystemDefault));
    }

    #[test]
    fn it_is_kept_and_can_be_turned_off() {
        let store = Store::open_in_memory().unwrap();
        assert_eq!(load(&store), None);
        let usb = ringer("usb", "USB Speaker");
        save(&store, Some(&usb));
        assert_eq!(load(&store), Some(usb));
        save(&store, None);
        assert_eq!(load(&store), None);
    }
}
