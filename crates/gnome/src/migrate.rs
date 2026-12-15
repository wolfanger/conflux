//! Teams RS was renamed Conflux on 2026-12-15. Its folders were named after the old program,
//! `teams-rs-gnome`: on the first start under the new name they move to `conflux`, so the cache,
//! preferences and sign-in browser profile carry over and nobody signs in again. An entry moves
//! only when the new name is free, and a browser profile only while no browser has it open.

use std::path::{Path, PathBuf};

use gtk::glib;

use crate::{APP_ID, PROJECT};

const OLD_PROJECT: &str = "teams-rs-gnome";
const OLD_APP_ID: &str = "io.github.teamsrsgnome.TeamsRs";

/// Moves what the app kept under its old name. Runs before any path is read.
pub fn run() {
    move_folders(
        &glib::user_data_dir(),
        &glib::home_dir().join(".var/app"),
        &[glib::user_config_dir(), glib::user_cache_dir()],
    );
    move_autostart();
}

/// `data`: the data folder; `flatpak_apps`: `~/.var/app`; `others`: config and cache folders.
fn move_folders(data: &Path, flatpak_apps: &Path, others: &[PathBuf]) {
    // The cache of each account (`teams-rs-gnome`, `teams-rs-gnome-work`) and the sign-in
    // browser profiles (`teams-rs-gnome-chrome`, `teams-rs-gnome-firefox.mode`) sit side by side
    // in the data folder; those of Flatpak browsers in the browser's own.
    let mut parents = vec![data.to_path_buf()];
    if let Ok(apps) = std::fs::read_dir(flatpak_apps) {
        parents.extend(apps.flatten().map(|app| app.path().join("data")));
    }
    for parent in parents {
        let Ok(entries) = std::fs::read_dir(&parent) else {
            continue;
        };
        let mut modes = Vec::new();
        for entry in entries.flatten() {
            let old = entry.file_name().to_string_lossy().into_owned();
            let Some(name) = new_name(&old) else {
                continue;
            };
            if old.ends_with(".mode") {
                modes.push((old, name));
            } else {
                move_entry(&entry.path(), &parent.join(name));
            }
        }
        // A profile's `.mode` file goes with it: not while the profile stays behind (in use).
        for (old, name) in modes {
            if !parent.join(old.trim_end_matches(".mode")).exists() {
                move_entry(&parent.join(&old), &parent.join(name));
            }
        }
    }
    for parent in others {
        move_entry(&parent.join(OLD_PROJECT), &parent.join(PROJECT));
    }
}

/// `teams-rs-gnome` and `teams-rs-gnome-<anything>` under the new name; any other name is not
/// the app's.
fn new_name(name: &str) -> Option<String> {
    let rest = name.strip_prefix(OLD_PROJECT)?;
    (rest.is_empty() || rest.starts_with('-') || rest.starts_with('.'))
        .then(|| format!("{PROJECT}{rest}"))
}

fn move_entry(from: &Path, to: &Path) {
    if from.symlink_metadata().is_err() || to.symlink_metadata().is_ok() {
        return;
    }
    if in_use(from) {
        log::warn!("{} is in use; it moves on a later start", from.display());
        return;
    }
    match std::fs::rename(from, to) {
        Ok(()) => log::info!("moved {} to {}", from.display(), to.display()),
        Err(error) => log::warn!("{} not moved to {}: {error}", from.display(), to.display()),
    }
}

/// A browser has the profile open (a Teams RS still running, say). Chromium's `SingletonLock` and
/// Firefox's `lock` link to `<host>-<pid>` or `<address>:+<pid>`; a lock whose browser is gone
/// (it crashed) holds nothing.
fn in_use(profile: &Path) -> bool {
    ["SingletonLock", "lock"].iter().any(|lock| {
        let Ok(target) = std::fs::read_link(profile.join(lock)) else {
            return false;
        };
        let target = target.to_string_lossy();
        let digits = target.len() - target.trim_end_matches(|c: char| c.is_ascii_digit()).len();
        let pid = &target[target.len() - digits..];
        pid.is_empty() || Path::new("/proc").join(pid).exists()
    })
}

/// The login entry names the old program: it is written again for this one, as it was set.
fn move_autostart() {
    let directory = glib::user_config_dir().join("autostart");
    let old: PathBuf = directory.join(format!("{OLD_APP_ID}.desktop"));
    let Ok(entry) = std::fs::read_to_string(&old) else {
        return;
    };
    if directory.join(format!("{APP_ID}.desktop")).exists() {
        let _ = std::fs::remove_file(&old);
        return;
    }
    let background = entry
        .lines()
        .any(|line| line.starts_with("Exec=") && line.contains("--background"));
    crate::settings::apply_autostart(true, background);
    let _ = std::fs::remove_file(&old);
    log::info!("auto-start entry moved to {APP_ID}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_apps_own_names_move() {
        assert_eq!(new_name("teams-rs-gnome").as_deref(), Some("conflux"));
        assert_eq!(
            new_name("teams-rs-gnome-work").as_deref(),
            Some("conflux-work")
        );
        assert_eq!(
            new_name("teams-rs-gnome-chrome.mode").as_deref(),
            Some("conflux-chrome.mode")
        );
        assert_eq!(new_name("teams-rs-gnomes"), None);
        assert_eq!(new_name("rusty-teams"), None);
    }

    #[test]
    fn folders_move_unless_taken_or_open() {
        let root = std::env::temp_dir().join(format!("conflux-migrate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (data, apps, config) = (root.join("data"), root.join("apps"), root.join("config"));
        let flatpak = apps.join("org.chromium.Chromium/data");
        for folder in [
            data.join("teams-rs-gnome"),
            data.join("teams-rs-gnome-work"),
            data.join("teams-rs-gnome-chrome"),
            data.join("rusty-teams"),
            flatpak.join("teams-rs-gnome-chrome"),
            config.join("teams-rs-gnome"),
            config.join("conflux"),
        ] {
            std::fs::create_dir_all(folder).unwrap();
        }
        std::fs::write(data.join("teams-rs-gnome-chrome.mode"), "x").unwrap();
        std::fs::write(flatpak.join("teams-rs-gnome-chrome.mode"), "x").unwrap();
        // Left by a browser that is gone: the profile moves anyway.
        std::os::unix::fs::symlink(
            "host-4000000000",
            data.join("teams-rs-gnome-chrome/SingletonLock"),
        )
        .unwrap();
        // A browser still has this profile open.
        std::os::unix::fs::symlink(
            "host-1",
            flatpak.join("teams-rs-gnome-chrome/SingletonLock"),
        )
        .unwrap();

        move_folders(&data, &apps, std::slice::from_ref(&config));

        for moved in [
            "conflux",
            "conflux-work",
            "conflux-chrome",
            "conflux-chrome.mode",
        ] {
            assert!(data.join(moved).exists(), "{moved}");
        }
        assert!(!data.join("teams-rs-gnome").exists());
        assert!(data.join("rusty-teams").exists());
        assert!(
            flatpak.join("teams-rs-gnome-chrome").exists(),
            "open profile stays"
        );
        assert!(
            flatpak.join("teams-rs-gnome-chrome.mode").exists(),
            "and so does its mode file"
        );
        assert!(!flatpak.join("conflux-chrome").exists());
        // The new name was taken: the old folder stays where it is.
        assert!(config.join("teams-rs-gnome").exists());
        std::fs::remove_dir_all(&root).unwrap();
    }
}
