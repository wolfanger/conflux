//! App preferences, kept as a small JSON file in the user config folder. GSettings would need a
//! compiled schema installed before `cargo run` works, so a file keeps development simple.

use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Closing the window hides it; the app keeps syncing and notifying.
    pub run_in_background: bool,
    pub notifications: bool,
    /// Start when the user logs in.
    pub autostart: bool,
    /// Started on login: stay in the background instead of opening the window.
    pub open_in_background: bool,
    pub channel_post_order: ChannelPostOrder,
}

/// The order of a channel's posts, Rusty Teams' `ChannelPostOrder` (its Settings › Chats, kept
/// locally there too): by each post's newest activity.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelPostOrder {
    /// The newest at the bottom, above the box, as in a chat.
    OldestFirst,
    /// Teams' Posts feed: the newest activity on top. Also what an unknown value reads as.
    #[default]
    #[serde(other)]
    NewestFirst,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            run_in_background: true,
            notifications: true,
            autostart: false,
            open_in_background: true,
            channel_post_order: ChannelPostOrder::default(),
        }
    }
}

/// The demo keeps its preferences here, in memory: it changes nothing of a real install, neither
/// the settings file nor the login entry.
static DEMO: AtomicBool = AtomicBool::new(false);
static IN_MEMORY: Mutex<Option<Settings>> = Mutex::new(None);

pub fn keep_in_memory() {
    DEMO.store(true, Ordering::Relaxed);
}

fn demo() -> bool {
    DEMO.load(Ordering::Relaxed)
}

fn folder() -> PathBuf {
    crate::paths::config_dir()
}

fn path() -> PathBuf {
    folder().join("settings.json")
}

impl Settings {
    pub fn load() -> Settings {
        if demo() {
            return IN_MEMORY
                .lock()
                .ok()
                .and_then(|settings| settings.clone())
                .unwrap_or_default();
        }
        std::fs::read_to_string(path())
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        if demo() {
            if let Ok(mut settings) = IN_MEMORY.lock() {
                *settings = Some(self.clone());
            }
            return;
        }
        let result = std::fs::create_dir_all(folder()).and_then(|()| {
            let text = serde_json::to_string_pretty(self).unwrap_or_default();
            std::fs::write(path(), text)
        });
        if let Err(error) = result {
            log::warn!("settings not saved: {error}");
        }
    }
}

/// Writes or removes `~/.config/autostart/<app id>.desktop`, and says whether it did. Inside
/// Flatpak this needs the Background portal instead; the file approach covers installs on the host.
pub fn apply_autostart(enabled: bool, background: bool) -> bool {
    if demo() {
        return true;
    }
    let directory = gtk::glib::user_config_dir().join("autostart");
    let file = directory.join(format!("{}.desktop", crate::APP_ID));
    if !enabled {
        return std::fs::remove_file(&file).is_ok() || !file.exists();
    }
    let executable = executable();
    let flag = if background { " --background" } else { "" };
    let entry = format!(
        "[Desktop Entry]\nType=Application\nName={}\nExec=\"{executable}\"{flag}\nIcon={}\nX-GNOME-Autostart-enabled=true\nNoDisplay=true\n",
        crate::APP_NAME,
        crate::APP_ID
    );
    let result = std::fs::create_dir_all(&directory).and_then(|()| std::fs::write(&file, entry));
    if let Err(error) = &result {
        log::warn!("autostart entry not written: {error}");
    }
    result.is_ok()
}

/// The program the login entry starts: this one, but an installed `conflux` rather than a
/// development build (`cargo run`), which `cargo clean` removes.
fn executable() -> String {
    let current = std::env::current_exe().ok();
    let development = current
        .as_ref()
        .is_some_and(|path| path.components().any(|part| part.as_os_str() == "target"));
    let installed = || {
        let paths = std::env::var_os("PATH")?;
        std::env::split_paths(&paths)
            .map(|folder| folder.join(crate::PROJECT))
            .find(|path| path.is_file())
    };
    let chosen = if development {
        installed().or(current)
    } else {
        current
    };
    chosen.map_or_else(
        || crate::PROJECT.to_owned(),
        |path| path.display().to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_posts_default_to_newest_first_and_an_unknown_order_keeps_the_rest() {
        assert_eq!(
            Settings::default().channel_post_order,
            ChannelPostOrder::NewestFirst
        );
        let old: Settings = serde_json::from_str(r#"{"notifications": false}"#).unwrap();
        assert_eq!(old.channel_post_order, ChannelPostOrder::NewestFirst);
        let oldest: Settings =
            serde_json::from_str(r#"{"channel_post_order": "oldest_first"}"#).unwrap();
        assert_eq!(oldest.channel_post_order, ChannelPostOrder::OldestFirst);
        let unknown: Settings =
            serde_json::from_str(r#"{"notifications": false, "channel_post_order": "sideways"}"#)
                .unwrap();
        assert!(!unknown.notifications);
        assert_eq!(unknown.channel_post_order, ChannelPostOrder::NewestFirst);
    }
}
