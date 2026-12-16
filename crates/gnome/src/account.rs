//! Which kind of Microsoft account an account folder signs in with: a work or school account
//! (Teams on `teams.cloud.microsoft`) or a personal one (Teams Free on `teams.live.com`), and
//! what the app offers for each. After Rusty Teams' `crates/app-base/src/account_context.rs` and
//! `capabilities.rs` (ADR 0031): one kind per account folder, kept in `account-context.json`;
//! `--account` gives another folder, so a work and a personal account can run side by side.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const CONTEXT_FILE: &str = "account-context.json";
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
        std::fs::write(path, bytes)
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

/// The kind kept for this account folder. Without one, a folder that already ran the work path
/// (its cache, its organizations or its sign-in browser profile) stays work without asking, as
/// Rusty Teams' `load_or_detect_existing`; `None` means a first start, which asks for an email.
pub fn load_or_detect() -> Option<AccountContext> {
    load_or_detect_in(
        &crate::paths::data_dir(),
        &gtk::glib::user_data_dir(),
        crate::paths::scope(),
    )
}

fn load_or_detect_in(data_dir: &Path, profile_root: &Path, scope: &str) -> Option<AccountContext> {
    let path = data_dir.join(CONTEXT_FILE);
    if path.is_file() {
        return Some(AccountContext::load(&path));
    }
    let traces = [
        data_dir.join(crate::orgs::HOME_DATABASE),
        data_dir.join(crate::orgs::ORGS_FILE),
    ];
    let profiles =
        ["chrome", "firefox"].map(|engine| profile_root.join(format!("{scope}-{engine}")));
    let worked_before =
        traces.iter().any(|trace| trace.is_file()) || profiles.iter().any(|dir| dir.is_dir());
    if !worked_before {
        return None;
    }
    let context = AccountContext::default();
    if let Err(error) = context.save(&path) {
        log::warn!("{CONTEXT_FILE} not saved: {error}");
    }
    Some(context)
}

/// Keeps `context` for this account folder from now on.
pub fn adopt(context: TeamsContext, account_key: &str) -> AccountContext {
    adopt_in(&path(), context, account_key)
}

fn adopt_in(path: &Path, context: TeamsContext, account_key: &str) -> AccountContext {
    let adopted = AccountContext {
        context,
        account_key: account_key.trim().to_owned(),
    };
    if let Err(error) = adopted.save(path) {
        log::warn!("{CONTEXT_FILE} not saved: {error}");
    }
    adopted
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_that_ran_the_work_path_stays_work_without_asking() {
        let folder = tempfile::tempdir().unwrap();
        let data = folder.path().join("conflux");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join(crate::orgs::HOME_DATABASE), b"").unwrap();
        let found = load_or_detect_in(&data, folder.path(), "conflux");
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
        let found = load_or_detect_in(&data, folder.path(), "conflux-home");
        assert_eq!(found.map(|found| found.context), Some(TeamsContext::Work));
    }

    #[test]
    fn another_accounts_folder_does_not_make_this_one_work() {
        let folder = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(folder.path().join("conflux-chrome")).unwrap();
        let data = folder.path().join("conflux-home");
        assert_eq!(
            load_or_detect_in(&data, folder.path(), "conflux-home"),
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
        assert_eq!(personal.account_key, "ada@outlook.example");
        assert_eq!(
            load_or_detect_in(&data, folder.path(), "conflux"),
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
