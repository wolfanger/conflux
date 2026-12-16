//! Where the app keeps its files: named after the project, plus `-<name>` for `--account <name>`.
//! The backend's own folder scheme (`rusty-teams-*`) is not used, so this app never shares a
//! cache or sign-in profile with an installed Rusty Teams.

use std::path::PathBuf;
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
