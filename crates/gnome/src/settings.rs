//! App preferences, kept as a small JSON file in the user config folder. GSettings would need a
//! compiled schema installed before `cargo run` works, so a file keeps development simple.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Closing the window hides it; the app keeps syncing and notifying.
    pub run_in_background: bool,
    pub notifications: bool,
    /// Start hidden when the user logs in.
    pub autostart: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            run_in_background: true,
            notifications: true,
            autostart: false,
        }
    }
}

fn folder() -> PathBuf {
    gtk::glib::user_config_dir().join("rusty-teams-gnome")
}

fn path() -> PathBuf {
    folder().join("settings.json")
}

impl Settings {
    pub fn load() -> Settings {
        std::fs::read_to_string(path())
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        let result = std::fs::create_dir_all(folder()).and_then(|()| {
            let text = serde_json::to_string_pretty(self).unwrap_or_default();
            std::fs::write(path(), text)
        });
        if let Err(error) = result {
            log::warn!("settings not saved: {error}");
        }
    }
}

/// Writes or removes `~/.config/autostart/<app id>.desktop`. Inside Flatpak this needs the
/// Background portal instead; the file approach covers installs on the host.
pub fn apply_autostart(enabled: bool) {
    let directory = gtk::glib::user_config_dir().join("autostart");
    let file = directory.join(format!("{}.desktop", crate::APP_ID));
    if !enabled {
        let _ = std::fs::remove_file(&file);
        return;
    }
    let executable = std::env::current_exe()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|_| "rusty-teams-gnome".to_owned());
    let entry = format!(
        "[Desktop Entry]\nType=Application\nName={}\nExec=\"{executable}\" --background\nIcon={}\nX-GNOME-Autostart-enabled=true\nNoDisplay=true\n",
        crate::APP_NAME,
        crate::APP_ID
    );
    let result = std::fs::create_dir_all(&directory).and_then(|()| std::fs::write(&file, entry));
    if let Err(error) = result {
        log::warn!("autostart entry not written: {error}");
    }
}
