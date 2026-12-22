//! Which kind of Microsoft account an account folder signs in with: a work or school account
//! (Teams on `teams.cloud.microsoft`) or a personal one (Teams Free on `teams.live.com`), and
//! what the app offers for each. After Rusty Teams' `crates/app-base/src/account_context.rs` and
//! `capabilities.rs` (ADR 0031): one kind per account folder, kept in `account-context.json`;
//! `--account` gives another folder, so a work and a personal account can run side by side.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const CONTEXT_FILE: &str = "account-context.json";
/// Left by Switch Account (Rusty Teams' `SKIP_PROFILE_DETECTION_FILE`): the next start asks for
/// the email even though the folder ran the work path; saving a choice removes it.
const SKIP_DETECTION_FILE: &str = "switch-account-skip-profile-detection";
/// The folders' name before the app was Conflux (`migrate.rs`).
const OLD_PREFIX: &str = "teams-rs-gnome";
/// The personal account's cache, beside the work one (`cache.sqlite3`), as in Rusty Teams.
pub const PERSONAL_DATABASE: &str = "cache-personal.sqlite3";

/// The product path an account folder runs (Rusty Teams' `TeamsContext`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TeamsContext {
    #[default]
    Work,
    Personal,
}

impl TeamsContext {
    pub fn capabilities(self) -> Capabilities {
        Capabilities::for_context(self)
    }

    /// Where pictures in messages are kept, in the account's folder.
    pub fn image_directory(self) -> &'static str {
        match self {
            TeamsContext::Work => "images",
            TeamsContext::Personal => "images-personal",
        }
    }

    /// Added to the sign-in browser's profile name: the personal account has its own profile
    /// (`conflux-chrome-personal`), so neither signs the other out.
    pub fn profile_suffix(self) -> &'static str {
        match self {
            TeamsContext::Work => "",
            TeamsContext::Personal => "-personal",
        }
    }

    /// What Microsoft's user realm says about an email: a consumer domain is personal, anything
    /// else (also no answer) work, as Rusty Teams' `finish_cold_start_email`.
    pub fn of_realm(realm: session::RealmKind) -> TeamsContext {
        match realm {
            session::RealmKind::Personal => TeamsContext::Personal,
            session::RealmKind::Work | session::RealmKind::Unknown => TeamsContext::Work,
        }
    }
}

/// What the app offers for an account kind (Rusty Teams' `Capabilities`). Per GUARDRAILS.md
/// nothing shows for what the personal path does not do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capabilities {
    /// The Teams tab: teams and channels.
    pub teams_and_channels: bool,
    /// Guest organizations in the account menu.
    pub guest_orgs: bool,
    pub calendar: bool,
    /// Calls, meetings and the call devices.
    pub calls: bool,
    /// Your status and status message, set in the account (Rusty Teams' `work_presence`).
    pub own_status: bool,
    /// The Activity feed, which only the work path reads.
    pub activity: bool,
    /// Files: attaching, downloading, a chat's Shared files.
    pub files: bool,
    /// Starting a new chat (it needs the work path's sync engine in Rusty Teams too).
    pub new_chat: bool,
    /// Forwarding messages: the work path's chat service call (`forward_messages`).
    pub forward: bool,
}

impl Capabilities {
    pub fn for_context(context: TeamsContext) -> Capabilities {
        let work = context == TeamsContext::Work;
        Capabilities {
            teams_and_channels: work,
            guest_orgs: work,
            calendar: work,
            calls: work,
            own_status: work,
            activity: work,
            files: work,
            new_chat: work,
            forward: work,
        }
    }
}

/// The kind chosen for an account folder, and the email typed at the first start.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct AccountContext {
    pub context: TeamsContext,
    /// The email typed at the first start; emptied once a work sign-in finished.
    #[serde(default)]
    pub account_key: String,
}

impl AccountContext {
    /// The email typed at the first start. `None` for a key that is no email.
    pub fn typed_email(&self) -> Option<&str> {
        let key = self.account_key.trim();
        key.contains('@').then_some(key)
    }

    pub fn load(path: &Path) -> AccountContext {
        std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let bytes = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        std::fs::write(path, bytes)?;
        // A pending Switch Account has served its purpose once a choice is saved.
        let _ = std::fs::remove_file(skip_marker(path));
        Ok(())
    }

    /// Empties a typed email in the file and keeps the rest: once a sign-in has finished that
    /// email names nobody, the sign-in may have ended in another account.
    pub fn forget_typed_email(path: &Path) -> std::io::Result<()> {
        let mut context = AccountContext::load(path);
        if context.typed_email().is_none() {
            return Ok(());
        }
        context.account_key.clear();
        context.save(path)
    }
}

/// The account folder's file.
pub fn path() -> PathBuf {
    crate::paths::data_dir().join(CONTEXT_FILE)
}

fn skip_marker(context_path: &Path) -> PathBuf {
    context_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(SKIP_DETECTION_FILE)
}

/// The kind kept for this account folder. Without one, a folder that already ran the work path
/// (its cache, its organizations or its sign-in browser profile) stays work without asking, as
/// Rusty Teams' `load_or_detect_existing`; `None` means a first start, which asks for an email.
pub fn load_or_detect() -> Option<AccountContext> {
    load_or_detect_in(
        &crate::paths::data_dir(),
        &gtk::glib::user_data_dir(),
        &gtk::glib::home_dir().join(".var/app"),
        crate::paths::scope(),
    )
}

/// `data_root` holds the account folders, the sign-in profiles and the profiles' `.mode` files
/// (wherever the profile is); a Flatpak browser keeps its profile in its own folder under
/// `flatpak_apps` (`browser::Config`).
fn load_or_detect_in(
    data_dir: &Path,
    data_root: &Path,
    flatpak_apps: &Path,
    scope: &str,
) -> Option<AccountContext> {
    let path = data_dir.join(CONTEXT_FILE);
    if path.is_file() {
        return Some(AccountContext::load(&path));
    }
    if skip_marker(&path).is_file() {
        return None;
    }
    if !ran_work_path(data_root, flatpak_apps, scope) {
        // The same folder under its old name, which `migrate.rs` has not moved yet (Teams RS
        // still ran). Nothing is saved: a new folder would keep the move from happening.
        let old_scope = scope.replacen(crate::PROJECT, OLD_PREFIX, 1);
        return ran_work_path(data_root, flatpak_apps, &old_scope).then(AccountContext::default);
    }
    let context = AccountContext::default();
    if let Err(error) = context.save(&path) {
        log::warn!("{CONTEXT_FILE} not saved: {error}");
    }
    Some(context)
}

/// The account folder `scope` has a cache or organizations, or its sign-in browser left a
/// profile (also a Flatpak browser's) or its `.mode` file.
fn ran_work_path(data_root: &Path, flatpak_apps: &Path, scope: &str) -> bool {
    let data_dir = data_root.join(scope);
    let traces = [crate::orgs::HOME_DATABASE, crate::orgs::ORGS_FILE];
    if traces.iter().any(|file| data_dir.join(file).is_file()) {
        return true;
    }
    let mut parents = vec![data_root.to_path_buf()];
    if let Ok(apps) = std::fs::read_dir(flatpak_apps) {
        parents.extend(apps.flatten().map(|app| app.path().join("data")));
    }
    ["chrome", "firefox"].iter().any(|engine| {
        let profile = format!("{scope}-{engine}");
        data_root.join(format!("{profile}.mode")).is_file()
            || parents.iter().any(|parent| parent.join(&profile).is_dir())
    })
}

/// Rusty Teams' Switch account (`clear_and_skip_profile_detection`): forgets the kind, so the
/// email is asked for again, also on the next start.
pub fn clear() {
    clear_in(&path());
}

fn clear_in(context_path: &Path) {
    let marker = skip_marker(context_path);
    if let Some(parent) = marker.parent()
        && let Err(error) = std::fs::create_dir_all(parent)
    {
        log::warn!("switch account: folder not created: {error}");
        return;
    }
    if let Err(error) = std::fs::write(&marker, b"") {
        log::warn!("switch account: marker not written: {error}");
        return;
    }
    match std::fs::remove_file(context_path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            let _ = std::fs::remove_file(&marker);
            log::warn!("switch account: {CONTEXT_FILE} not removed: {error}");
        }
    }
}

/// Keeps `context` for this account folder from now on.
pub fn adopt(context: TeamsContext, account_key: &str) -> AccountContext {
    adopt_in(&path(), context, account_key)
}

/// A personal account keeps no email: only a work account's first sign-in uses it (Rusty
/// Teams' `TypedEmail` is work only).
fn adopt_in(path: &Path, context: TeamsContext, account_key: &str) -> AccountContext {
    let account_key = match context {
        TeamsContext::Work => account_key.trim().to_owned(),
        TeamsContext::Personal => String::new(),
    };
    let adopted = AccountContext {
        context,
        account_key,
    };
    if let Err(error) = adopted.save(path) {
        log::warn!("{CONTEXT_FILE} not saved: {error}");
    }
    adopted
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_flatpaks() -> PathBuf {
        PathBuf::from("/nonexistent/.var/app")
    }

    #[test]
    fn a_flatpak_browser_profile_or_a_mode_file_is_a_work_install_too() {
        let folder = tempfile::tempdir().unwrap();
        let apps = folder.path().join("apps");
        let data = folder.path().join("conflux-a");
        std::fs::create_dir_all(apps.join("org.mozilla.firefox/data/conflux-a-firefox")).unwrap();
        let found = load_or_detect_in(&data, folder.path(), &apps, "conflux-a");
        assert_eq!(found.map(|found| found.context), Some(TeamsContext::Work));
        let data = folder.path().join("conflux-b");
        std::fs::write(folder.path().join("conflux-b-chrome.mode"), b"").unwrap();
        let found = load_or_detect_in(&data, folder.path(), &apps, "conflux-b");
        assert_eq!(found.map(|found| found.context), Some(TeamsContext::Work));
    }

    #[test]
    fn a_folder_not_moved_yet_is_work_and_nothing_is_written() {
        let folder = tempfile::tempdir().unwrap();
        let old = folder.path().join("teams-rs-gnome-work");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join(crate::orgs::HOME_DATABASE), b"").unwrap();
        let data = folder.path().join("conflux-work");
        let found = load_or_detect_in(&data, folder.path(), &no_flatpaks(), "conflux-work");
        assert_eq!(found, Some(AccountContext::default()));
        // The move needs the new folder free.
        assert!(!data.exists());
    }

    #[test]
    fn switch_account_asks_again_until_a_choice_is_saved() {
        let folder = tempfile::tempdir().unwrap();
        let data = folder.path().join("conflux");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join(crate::orgs::HOME_DATABASE), b"").unwrap();
        let path = data.join(CONTEXT_FILE);
        adopt_in(&path, TeamsContext::Personal, "");
        clear_in(&path);
        assert!(!path.exists());
        assert_eq!(
            load_or_detect_in(&data, folder.path(), &no_flatpaks(), "conflux"),
            None
        );
        adopt_in(&path, TeamsContext::Work, "");
        assert!(!skip_marker(&path).exists());
        assert_eq!(
            load_or_detect_in(&data, folder.path(), &no_flatpaks(), "conflux"),
            Some(AccountContext::default())
        );
    }

    #[test]
    fn a_folder_that_ran_the_work_path_stays_work_without_asking() {
        let folder = tempfile::tempdir().unwrap();
        let data = folder.path().join("conflux");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join(crate::orgs::HOME_DATABASE), b"").unwrap();
        let found = load_or_detect_in(&data, folder.path(), &no_flatpaks(), "conflux");
        assert_eq!(found, Some(AccountContext::default()));
        // Kept for the next start.
        assert_eq!(
            AccountContext::load(&data.join(CONTEXT_FILE)).context,
            TeamsContext::Work
        );
    }

    #[test]
    fn a_sign_in_profile_alone_is_a_work_install_too() {
        let folder = tempfile::tempdir().unwrap();
        let data = folder.path().join("conflux-home");
        std::fs::create_dir_all(folder.path().join("conflux-home-firefox")).unwrap();
        let found = load_or_detect_in(&data, folder.path(), &no_flatpaks(), "conflux-home");
        assert_eq!(found.map(|found| found.context), Some(TeamsContext::Work));
    }

    #[test]
    fn another_accounts_folder_does_not_make_this_one_work() {
        let folder = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(folder.path().join("conflux-chrome")).unwrap();
        let data = folder.path().join("conflux-home");
        assert_eq!(
            load_or_detect_in(&data, folder.path(), &no_flatpaks(), "conflux-home"),
            None
        );
        assert!(!data.join(CONTEXT_FILE).exists());
    }

    #[test]
    fn the_kept_choice_wins_over_traces() {
        let folder = tempfile::tempdir().unwrap();
        let data = folder.path().join("conflux");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join(crate::orgs::HOME_DATABASE), b"").unwrap();
        let personal = adopt_in(
            &data.join(CONTEXT_FILE),
            TeamsContext::Personal,
            " ada@outlook.example ",
        );
        // Only a work sign-in uses the typed email.
        assert_eq!(personal.account_key, "");
        assert_eq!(
            load_or_detect_in(&data, folder.path(), &no_flatpaks(), "conflux"),
            Some(personal)
        );
    }

    #[test]
    fn a_finished_sign_in_forgets_the_typed_email_and_keeps_the_kind() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(CONTEXT_FILE);
        AccountContext::forget_typed_email(&path).unwrap();
        assert!(!path.exists());
        adopt_in(&path, TeamsContext::Work, "ada@contoso.example");
        assert_eq!(
            AccountContext::load(&path).typed_email(),
            Some("ada@contoso.example")
        );
        AccountContext::forget_typed_email(&path).unwrap();
        assert_eq!(AccountContext::load(&path), AccountContext::default());
        assert_eq!(
            AccountContext {
                account_key: "abc".into(),
                ..AccountContext::default()
            }
            .typed_email(),
            None
        );
    }

    #[test]
    fn the_file_reads_as_rusty_teams_writes_it() {
        let read: AccountContext =
            serde_json::from_str(r#"{"context":"personal","account_key":""}"#).unwrap();
        assert_eq!(read.context, TeamsContext::Personal);
        let read: AccountContext = serde_json::from_str(r#"{"context":"work"}"#).unwrap();
        assert_eq!(read, AccountContext::default());
    }

    #[test]
    fn personal_hides_what_its_path_does_not_do() {
        let personal = TeamsContext::Personal.capabilities();
        assert!(!personal.teams_and_channels);
        assert!(!personal.guest_orgs);
        assert!(!personal.calendar);
        assert!(!personal.calls);
        assert!(!personal.own_status);
        assert!(!personal.activity);
        assert!(!personal.files);
        assert!(!personal.new_chat);
        let work = TeamsContext::Work.capabilities();
        assert!(work.teams_and_channels && work.calendar && work.calls && work.files);
        assert!(work.own_status && work.activity && work.guest_orgs && work.new_chat);
    }

    #[test]
    fn a_consumer_email_is_personal_and_anything_else_work() {
        assert_eq!(
            TeamsContext::of_realm(session::RealmKind::Personal),
            TeamsContext::Personal
        );
        assert_eq!(
            TeamsContext::of_realm(session::RealmKind::Unknown),
            TeamsContext::Work
        );
        assert_eq!(TeamsContext::Personal.profile_suffix(), "-personal");
        assert_ne!(
            TeamsContext::Work.image_directory(),
            TeamsContext::Personal.image_directory()
        );
    }
}
