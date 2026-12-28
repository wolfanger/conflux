//! Where the app keeps its files: named after the project, plus `-<name>` for `--account <name>`.
//! The backend's own folder scheme (`rusty-teams-*`) is not used, so this app never shares a
//! cache or sign-in profile with an installed Rusty Teams.

use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::PROJECT;

static SCOPE: OnceLock<String> = OnceLock::new();

/// Call once at start, before any path is read.
pub fn set_account(account: Option<&str>) -> Result<(), String> {
    let scope = match account {
        Some(name) => format!("{PROJECT}-{name}"),
        None => PROJECT.to_owned(),
    };
    // Validates the name and derives the sign-in browser's ports from it.
    store::account::select(&scope)?;
    let _ = SCOPE.set(scope);
    Ok(())
}

/// `conflux` or `conflux-<account>`.
pub fn scope() -> &'static str {
    SCOPE.get().map_or(PROJECT, String::as_str)
}

/// The id of a notification. GNOME tells notifications apart by the app and this id only, so the
/// accounts of `--account` have their name in it: withdrawing one's (`switch_account.rs`) must not
/// take another's. The main account's ids stay as they were, also for those already shown.
pub fn notification_id(id: &str) -> String {
    scoped_id(scope(), id)
}

fn scoped_id(scope: &str, id: &str) -> String {
    match scope.strip_prefix(PROJECT).filter(|name| !name.is_empty()) {
        Some(name) => format!("account{name}:{id}"),
        None => id.to_owned(),
    }
}

/// Cache database and other per-account data.
pub fn data_dir() -> PathBuf {
    gtk::glib::user_data_dir().join(scope())
}

/// App preferences, shared by all accounts.
pub fn config_dir() -> PathBuf {
    gtk::glib::user_config_dir().join(PROJECT)
}

/// Name of the sign-in browser profile folder for a browser engine (`chrome`, `firefox`); a
/// personal account's ends in `-personal`, as Rusty Teams' `rusty-teams-chrome-personal`.
pub fn browser_profile(engine: &str, context: crate::account::TeamsContext) -> String {
    format!("{}-{engine}{}", scope(), context.profile_suffix())
}

/// The account's folder holds its chats: nobody else on this computer may read it. A folder that
/// is there loses the others' rights; its parents stay as they are. Some file systems know no
/// rights and the folder may be somebody else's: the app works there too.
pub fn make_private(folder: &Path) {
    if let Err(error) = try_make_private(folder) {
        log::warn!("{} is not for this user only: {error}", folder.display());
    }
}

fn try_make_private(folder: &Path) -> io::Result<()> {
    if let Some(parent) = folder.parent() {
        std::fs::create_dir_all(parent)?;
    }
    match std::fs::DirBuilder::new().mode(0o700).create(folder) {
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            let mode = std::fs::metadata(folder)?.permissions().mode();
            if mode & 0o077 == 0 {
                return Ok(());
            }
            std::fs::set_permissions(folder, PermissionsExt::from_mode(mode & 0o700))
        }
        result => result,
    }
}

/// Writes a file that only the user may read, also one that others could read before.
pub fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    file.set_permissions(PermissionsExt::from_mode(0o600))?;
    file.write_all(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(path: &Path) -> u32 {
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn accounts_do_not_share_notification_ids() {
        assert_eq!(scoped_id("conflux", "ring-1"), "ring-1");
        assert_eq!(scoped_id("conflux-home", "ring-1"), "account-home:ring-1");
    }

    #[test]
    fn the_accounts_folder_and_files_are_for_the_user_only() {
        let root = tempfile::tempdir().unwrap();
        let shared = root.path().join("share");
        std::fs::create_dir(&shared).unwrap();
        std::fs::set_permissions(&shared, PermissionsExt::from_mode(0o755)).unwrap();
        let folder = shared.join("conflux");
        make_private(&folder);
        assert_eq!(mode(&folder), 0o700);
        for (before, after) in [(0o755, 0o700), (0o555, 0o500), (0o700, 0o700)] {
            std::fs::set_permissions(&folder, PermissionsExt::from_mode(before)).unwrap();
            make_private(&folder);
            assert_eq!(mode(&folder), after);
        }
        assert_eq!(mode(&shared), 0o755);

        let file = folder.join("account-context.json");
        write_private(&file, b"new").unwrap();
        assert_eq!(mode(&file), 0o600);
        std::fs::set_permissions(&file, PermissionsExt::from_mode(0o644)).unwrap();
        write_private(&file, b"{}").unwrap();
        assert_eq!(mode(&file), 0o600);
        assert_eq!(std::fs::read(&file).unwrap(), b"{}");
    }
}
