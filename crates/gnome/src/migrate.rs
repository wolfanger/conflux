//! Teams RS was renamed Conflux on 2026-12-15. Its folders were named after the old program,
//! `teams-rs-gnome`: on the first start under the new name they move to `conflux`, so the cache,
//! preferences and sign-in browser profile carry over and nobody signs in again.
//!
//! All of them move, or none: a Teams RS still running is asked to quit, and the sign-in browser
//! it left running is stopped; if a profile is still in use, nothing moves this time. Nothing
//! moves onto a name that is already taken.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gtk::glib::prelude::*;
use gtk::{gio, glib};

use crate::{APP_ID, PROJECT};

const OLD_PROJECT: &str = "teams-rs-gnome";
const OLD_APP_ID: &str = "io.github.teamsrsgnome.TeamsRs";
/// How long Teams RS, asked to quit, and its browser, asked to stop, get to go.
const WAIT: Duration = Duration::from_secs(5);

/// Moves what the app kept under its old name. Runs before any path is read.
pub fn run() {
    let moves = planned_moves(
        &glib::user_data_dir(),
        &glib::home_dir().join(".var/app"),
        &[glib::user_config_dir(), glib::user_cache_dir()],
    );
    if !moves.is_empty() {
        if !old_app_gone() {
            log::warn!("Teams RS is still running: its folders move on a later start");
            return;
        }
        for (from, _) in &moves {
            stop_own_browser(from);
        }
        if !move_all(&moves) {
            return;
        }
    }
    move_autostart();
}

/// What moves where: the cache of each account (`teams-rs-gnome`, `teams-rs-gnome-work`) and the
/// sign-in browser profiles (`teams-rs-gnome-chrome`) in the data folder, those of Flatpak
/// browsers in the browser's own (`flatpak_apps` is `~/.var/app`), and the config and cache
/// folders (`others`). A profile's `.mode` and `.mcas` files stay in the data folder wherever the
/// profile is, and move only with it.
fn planned_moves(data: &Path, flatpak_apps: &Path, others: &[PathBuf]) -> Vec<(PathBuf, PathBuf)> {
    let mut parents = vec![data.to_path_buf()];
    if let Ok(apps) = std::fs::read_dir(flatpak_apps) {
        parents.extend(apps.flatten().map(|app| app.path().join("data")));
    }
    let free =
        |from: &Path, to: &Path| from.symlink_metadata().is_ok() && to.symlink_metadata().is_err();
    let mut moves = Vec::new();
    let mut companions = Vec::new();
    for parent in &parents {
        let Ok(entries) = std::fs::read_dir(parent) else {
            continue;
        };
        for entry in entries.flatten() {
            let old = entry.file_name().to_string_lossy().into_owned();
            let Some(name) = new_name(&old) else {
                continue;
            };
            let (from, to) = (parent.join(&old), parent.join(name));
            if !free(&from, &to) {
                continue;
            }
            match old.split_once('.') {
                Some((profile, _)) => companions.push((profile.to_owned(), from, to)),
                None => moves.push((from, to)),
            }
        }
    }
    for (profile, from, to) in companions {
        let stays = parents.iter().any(|parent| {
            let path = parent.join(&profile);
            path.exists() && !moves.iter().any(|(moving, _)| *moving == path)
        });
        if !stays {
            moves.push((from, to));
        }
    }
    for parent in others {
        let (from, to) = (parent.join(OLD_PROJECT), parent.join(PROJECT));
        if free(&from, &to) {
            moves.push((from, to));
        }
    }
    moves
}

/// Moves everything, or nothing while a browser has one of the profiles open.
fn move_all(moves: &[(PathBuf, PathBuf)]) -> bool {
    if let Some((busy, _)) = moves.iter().find(|(from, _)| in_use(from)) {
        log::warn!("{} is in use: nothing moves this time", busy.display());
        return false;
    }
    for (from, to) in moves {
        match std::fs::rename(from, to) {
            Ok(()) => log::info!("moved {} to {}", from.display(), to.display()),
            Err(error) => log::warn!("{} not moved to {}: {error}", from.display(), to.display()),
        }
    }
    true
}

/// Teams RS is not running, or quit when asked (it asks first only during a call).
fn old_app_gone() -> bool {
    let Ok(bus) = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE) else {
        return true;
    };
    let running = || {
        bus.call_sync(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "NameHasOwner",
            Some(&(OLD_APP_ID,).to_variant()),
            Some(glib::VariantTy::new("(b)").expect("a valid type")),
            gio::DBusCallFlags::NONE,
            1000,
            gio::Cancellable::NONE,
        )
        .ok()
        .and_then(|reply| reply.get::<(bool,)>())
        .is_some_and(|(owned,)| owned)
    };
    if !running() {
        return true;
    }
    log::info!("asking Teams RS to quit");
    let no_parameters: Vec<glib::Variant> = Vec::new();
    let no_data = std::collections::HashMap::<String, glib::Variant>::new();
    let _ = bus.call_sync(
        Some(OLD_APP_ID),
        "/io/github/teamsrsgnome/TeamsRs",
        "org.gtk.Actions",
        "Activate",
        Some(&("quit", no_parameters, no_data).to_variant()),
        None,
        gio::DBusCallFlags::NONE,
        2000,
        gio::Cancellable::NONE,
    );
    wait_until(|| !running())
}

/// Stops the sign-in browser Teams RS left running on `profile`: only a browser whose command
/// line names that profile, so never the user's own.
fn stop_own_browser(profile: &Path) {
    let Some(pid) = lock_pid(profile) else {
        return;
    };
    let Ok(command_line) = std::fs::read(format!("/proc/{pid}/cmdline")) else {
        return;
    };
    let profile = profile.to_string_lossy();
    let chrome = format!("--user-data-dir={profile}");
    let ours = command_line
        .split(|byte| *byte == 0)
        .map(String::from_utf8_lossy)
        .any(|argument| argument == chrome || argument == profile);
    if !ours {
        return;
    }
    log::info!("stopping the sign-in browser of Teams RS ({pid})");
    let _ = std::process::Command::new("kill")
        .args(["-TERM", &pid])
        .status();
    wait_until(|| !Path::new("/proc").join(&pid).exists());
}

fn wait_until(done: impl Fn() -> bool) -> bool {
    let start = Instant::now();
    while !done() {
        if start.elapsed() > WAIT {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    true
}

/// `teams-rs-gnome` and `teams-rs-gnome-<anything>` under the new name; any other name is not
/// the app's.
fn new_name(name: &str) -> Option<String> {
    let rest = name.strip_prefix(OLD_PROJECT)?;
    (rest.is_empty() || rest.starts_with('-') || rest.starts_with('.'))
        .then(|| format!("{PROJECT}{rest}"))
}

/// The pid in a browser's profile lock: Chromium's `SingletonLock` and Firefox's `lock` link to
/// `<host>-<pid>` or `<address>:+<pid>`. Empty when the lock names none.
fn lock_pid(profile: &Path) -> Option<String> {
    ["SingletonLock", "lock"].iter().find_map(|lock| {
        let target = std::fs::read_link(profile.join(lock)).ok()?;
        let target = target.to_string_lossy();
        let digits = target.len() - target.trim_end_matches(|c: char| c.is_ascii_digit()).len();
        Some(target[target.len() - digits..].to_owned())
    })
}

/// A browser has the profile open. A lock whose browser is gone (it crashed) holds nothing.
/// A Flatpak browser writes the pid of its own sandbox, which the host may not see as such.
fn in_use(profile: &Path) -> bool {
    lock_pid(profile).is_some_and(|pid| pid.is_empty() || Path::new("/proc").join(pid).exists())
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
    if crate::settings::apply_autostart(true, background) {
        let _ = std::fs::remove_file(&old);
        log::info!("auto-start entry moved to {APP_ID}");
    }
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

    /// A scratch home: `data`, Flatpak `apps` and `config` folders under a fresh temp folder.
    struct Home {
        root: PathBuf,
        data: PathBuf,
        apps: PathBuf,
        config: PathBuf,
    }

    impl Home {
        fn new(name: &str) -> Home {
            let root = std::env::temp_dir().join(format!("conflux-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            let home = Home {
                data: root.join("data"),
                apps: root.join("apps"),
                config: root.join("config"),
                root,
            };
            for folder in [&home.data, &home.apps, &home.config] {
                std::fs::create_dir_all(folder).unwrap();
            }
            home
        }

        fn flatpak(&self) -> PathBuf {
            self.apps.join("org.chromium.Chromium/data")
        }

        fn folder(&self, path: PathBuf) -> PathBuf {
            std::fs::create_dir_all(&path).unwrap();
            path
        }

        fn lock(&self, profile: &Path, target: &str) {
            std::os::unix::fs::symlink(target, profile.join("SingletonLock")).unwrap();
        }

        fn migrate(&self) -> bool {
            move_all(&planned_moves(
                &self.data,
                &self.apps,
                std::slice::from_ref(&self.config),
            ))
        }
    }

    impl Drop for Home {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn everything_moves_but_taken_names() {
        let home = Home::new("move");
        let (data, config) = (&home.data, &home.config);
        for name in ["teams-rs-gnome", "teams-rs-gnome-work", "rusty-teams"] {
            home.folder(data.join(name));
        }
        let profile = home.folder(data.join("teams-rs-gnome-chrome"));
        // Left by a browser that is gone: it holds nothing.
        home.lock(&profile, "host-4000000000");
        std::fs::write(data.join("teams-rs-gnome-chrome.mode"), "x").unwrap();
        // A Flatpak browser's profile; its mode file is in the data folder.
        home.folder(home.flatpak().join("teams-rs-gnome-firefox"));
        std::fs::write(data.join("teams-rs-gnome-firefox.mode"), "x").unwrap();
        home.folder(config.join("teams-rs-gnome"));
        home.folder(config.join("conflux"));

        assert!(home.migrate());

        for moved in [
            "conflux",
            "conflux-work",
            "conflux-chrome",
            "conflux-chrome.mode",
            "conflux-firefox.mode",
        ] {
            assert!(data.join(moved).exists(), "{moved}");
        }
        assert!(home.flatpak().join("conflux-firefox").exists());
        assert!(data.join("rusty-teams").exists());
        // The new name was taken: the old folder stays where it is.
        assert!(config.join("teams-rs-gnome").exists());
    }

    #[test]
    fn nothing_moves_while_a_profile_is_open() {
        let home = Home::new("open");
        home.folder(home.data.join("teams-rs-gnome"));
        let profile = home.folder(home.flatpak().join("teams-rs-gnome-chrome"));
        // pid 1 is always running.
        home.lock(&profile, "host-1");

        assert!(!home.migrate());
        assert!(home.data.join("teams-rs-gnome").exists());
        assert!(!home.data.join("conflux").exists());
    }

    #[test]
    fn a_mode_file_stays_with_a_profile_that_cannot_move() {
        let home = Home::new("taken");
        home.folder(home.data.join("teams-rs-gnome-chrome"));
        home.folder(home.data.join("conflux-chrome"));
        std::fs::write(home.data.join("teams-rs-gnome-chrome.mode"), "x").unwrap();

        assert!(home.migrate());
        assert!(home.data.join("teams-rs-gnome-chrome.mode").exists());
        assert!(!home.data.join("conflux-chrome.mode").exists());
    }
}
