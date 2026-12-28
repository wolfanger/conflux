//! Switch Account to another email: which account is signed in here, and taking it off this
//! computer first, else its cache and its sign-in browser profile open it again whatever was
//! typed. After Rusty Teams' `sign_out.rs` and `work_sign_out.rs` (#617, #1466).
//!
//! The confirmed request is written to the account's folder and the app restarts; the removal runs
//! at the start, before the cache or the browser opens, so a start after a crash goes on with it.
//! (SQLite deletes a cache's journal by its name when the last connection closes: removing and
//! creating a cache under open connections could take the new one's.) Everything is renamed first
//! and deleted after: when something cannot be renamed all of it goes back and the old account
//! stays, and what cannot be deleted is no longer in the way of the new one.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use session::RealmKind;
use store::Store;

use crate::account::{AccountContext, CONTEXT_FILE, PERSONAL_DATABASE, TeamsContext};
use crate::orgs::{HOME_DATABASE, ORGS_FILE};

const REQUEST_FILE: &str = "switch-account.json";
/// Added to the name of what is about to be deleted.
const ASIDE: &str = ".removed";
/// Copies of pictures opened in the image viewer, from both kinds of account.
pub const OPENED_PICTURES: &str = "opened-pictures";
/// How a work account's cache names its user: by address and by sign-in name, which can differ.
const WORK_NAMES: [&str; 2] = ["me_email", "me_upn"];
/// The name the personal page showed last (Rusty Teams' `PERSONAL_CACHE_ACCOUNT_LIVE`).
pub const PERSONAL_NAME: &str = "personal.account.live";

/// What is known about the account kept on this computer for one kind (work or personal).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Kept {
    /// The names of the account that signed in.
    names: Vec<String>,
    /// The email typed for a sign-in that has not finished.
    typed: Option<String>,
    /// Something of an account is there, whoever it belongs to.
    traces: bool,
}

impl Kept {
    pub fn signed_in(email: &str) -> Kept {
        Kept {
            names: vec![email.to_owned()],
            typed: None,
            traces: true,
        }
    }

    pub fn is_signed_in(&self) -> bool {
        !self.names.is_empty()
    }

    /// Whether `email` names the kept account; before anybody signed in, the email typed for it.
    fn is(&self, email: &str) -> bool {
        let folded = |name: &str| name.trim().to_lowercase();
        let email = folded(email);
        if self.is_signed_in() {
            self.names.iter().any(|name| folded(name) == email)
        } else {
            self.typed
                .as_deref()
                .is_some_and(|name| folded(name) == email)
        }
    }
}

/// What a typed email leads to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    /// Nothing of another account is in the way.
    Open(TeamsContext),
    /// Another account has to go first; `None` when nothing says whose the data is.
    Ask(TeamsContext, Option<String>),
    /// Microsoft did not say what kind of account it is, and another one would have to go.
    NoAnswer,
}

/// `realm` is `None` when nobody answered. Without a clear answer an email that names the kept
/// personal account is that one, as in Rusty Teams' `cold_start`; any other starts as work.
pub fn plan(realm: Option<RealmKind>, work: &Kept, personal: &Kept, email: &str) -> Plan {
    let context = match realm {
        Some(RealmKind::Personal) => TeamsContext::Personal,
        Some(RealmKind::Unknown) | None if personal.is(email) && !work.is(email) => {
            TeamsContext::Personal
        }
        _ => TeamsContext::Work,
    };
    let kept = match context {
        TeamsContext::Work => work,
        TeamsContext::Personal => personal,
    };
    if !kept.traces || kept.is(email) {
        Plan::Open(context)
    } else if realm.is_none() {
        Plan::NoAnswer
    } else {
        Plan::Ask(context, kept.names.first().cloned())
    }
}

/// The confirmed switch, for the next start.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Request {
    /// Whose account goes, and what `email` signs in to.
    context: TeamsContext,
    email: String,
    /// The app's own settings, which are kept in the account's cache.
    settings: BTreeMap<String, String>,
    /// The old account is out of the way and only its renamed files are left to delete.
    removed: bool,
}

impl Request {
    fn load(path: &Path) -> io::Result<Option<Request>> {
        match std::fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map(Some)
                .map_err(io::Error::other),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Whole or not at all: the start after a crash relies on it.
    fn save(&self, path: &Path) -> io::Result<()> {
        let staged = path.with_extension("new");
        std::fs::write(&staged, serde_json::to_vec(self).map_err(io::Error::other)?)?;
        std::fs::File::open(&staged)?.sync_all()?;
        std::fs::rename(&staged, path)
    }
}

/// The folders this account's files are in. Every path below is one of these and a fixed name.
pub struct Places {
    data_dir: PathBuf,
    /// Holds the sign-in browser's profiles and their `.mode` and `.mcas` files.
    data_root: PathBuf,
    /// Where Flatpak and snap browsers keep the app's profiles.
    browser_folders: Vec<PathBuf>,
}

impl Places {
    pub fn current() -> Places {
        let home = gtk::glib::home_dir();
        let mut browser_folders = browser::flatpak_profile_folders(&home);
        browser_folders.extend(browser::snap_profile_folders(&home));
        Places {
            data_dir: crate::paths::data_dir(),
            data_root: gtk::glib::user_data_dir(),
            browser_folders,
        }
    }

    fn database(&self, context: TeamsContext) -> PathBuf {
        self.data_dir.join(match context {
            TeamsContext::Work => HOME_DATABASE,
            TeamsContext::Personal => PERSONAL_DATABASE,
        })
    }

    /// Who the home cache says is signed in: a guest organization is the same account.
    pub fn kept(&self, context: TeamsContext) -> Kept {
        let is_trace = |path: &PathBuf| !path.ends_with(OPENED_PICTURES);
        // Unlisted, something may be there: the user is asked.
        let traces = self
            .account_paths(context, "")
            .map_or(true, |paths| paths.iter().any(is_trace));
        let database = self.database(context);
        let store = database.is_file().then(|| Store::open(&database).ok());
        let keys: &[&str] = match context {
            TeamsContext::Work => &WORK_NAMES,
            TeamsContext::Personal => &[PERSONAL_NAME],
        };
        let names = store.flatten().map_or_else(Vec::new, |store| {
            keys.iter()
                .filter_map(|key| store.meta(key).ok().flatten())
                .filter(|name| !name.trim().is_empty())
                .collect()
        });
        let saved = AccountContext::load(&self.data_dir.join(CONTEXT_FILE));
        Kept {
            names,
            typed: (saved.context == context)
                .then(|| saved.typed_email().map(str::to_owned))
                .flatten(),
            traces,
        }
    }

    /// Writes down what the next start does. Nothing of the account changes before that.
    pub fn request(&self, context: TeamsContext, email: &str) -> io::Result<()> {
        let path = self.data_dir.join(REQUEST_FILE);
        // What an earlier switch could not delete has the names this one needs.
        if let Ok(Some(earlier)) = Request::load(&path)
            && earlier.removed
        {
            self.delete_aside(earlier.context)?;
        }
        let database = self.database(context);
        let settings = match database.is_file().then(|| Store::open(&database)) {
            Some(Ok(store)) => crate::calls::SETTINGS
                .iter()
                .filter_map(|key| Some(((*key).to_owned(), store.meta(key).ok()??)))
                .collect(),
            _ => BTreeMap::new(),
        };
        Request {
            context,
            email: email.trim().to_owned(),
            settings,
            removed: false,
        }
        .save(&path)
    }

    /// At the start, before anything of the account opens: does what [`Places::request`] left.
    /// An error means that the old account is still there, whole.
    pub fn finish(&self) -> io::Result<()> {
        let path = self.data_dir.join(REQUEST_FILE);
        let mut request = match Request::load(&path) {
            Ok(Some(request)) => request,
            Ok(None) => return Ok(()),
            Err(error) => {
                // Nothing says what was confirmed.
                std::fs::remove_file(&path)?;
                return Err(error);
            }
        };
        if !request.removed {
            let context_path = self.data_dir.join(CONTEXT_FILE);
            let context_before = std::fs::read(&context_path).ok();
            if let Err(error) = self.replace(&mut request, &path) {
                self.put_back(request.context);
                let restored = match context_before {
                    Some(bytes) => std::fs::write(&context_path, bytes),
                    None => remove(&context_path),
                };
                if let Err(error) = restored.and_then(|()| remove(&path)) {
                    log::warn!("switch account: not undone: {error}");
                }
                return Err(error);
            }
            log::info!("switch account: the earlier account is removed from this computer");
        }
        // The new account's files are not touched from here on.
        match self.delete_aside(request.context) {
            Ok(()) => {
                if let Err(error) = remove(&path) {
                    log::warn!("switch account: request not removed: {error}");
                }
            }
            Err(error) => log::warn!("switch account: tried again on the next start: {error}"),
        }
        Ok(())
    }

    /// Takes the old account out of the way and leaves the folder to the typed email.
    fn replace(&self, request: &mut Request, path: &Path) -> io::Result<()> {
        let context = request.context;
        for profile in self.profiles(context, "") {
            // `--account chrome` has its folder where this account has its Chrome profile.
            if [CONTEXT_FILE, HOME_DATABASE, PERSONAL_DATABASE]
                .iter()
                .any(|file| profile.join(file).exists())
            {
                return Err(io::Error::other(format!(
                    "{} belongs to another Conflux account",
                    profile.display()
                )));
            }
            if profile.is_dir() {
                browser::stop_browsers_holding(
                    browser::Platform::detect(),
                    &profile.to_string_lossy(),
                )
                .map_err(|error| io::Error::other(error.to_string()))?;
            }
        }
        for target in self.account_paths(context, "")? {
            let aside = with_suffix(&target, ASIDE);
            let moved = if aside.symlink_metadata().is_ok() {
                // An unfinished start moved the old one already and made this one.
                remove(&target)
            } else {
                std::fs::rename(&target, &aside)
            };
            moved.map_err(|error| io::Error::other(format!("{}: {error}", target.display())))?;
        }
        if !request.settings.is_empty() {
            self.keep_settings(request);
        }
        AccountContext {
            context,
            account_key: request.email.clone(),
        }
        .save(&self.data_dir.join(CONTEXT_FILE))?;
        request.removed = true;
        request.save(path)
    }

    /// The app's settings go into the new account's empty cache.
    fn keep_settings(&self, request: &Request) {
        let saved = Store::open(&self.database(request.context)).and_then(|store| {
            request
                .settings
                .iter()
                .try_for_each(|(key, value)| store.set_meta(key, value))
        });
        if let Err(error) = saved {
            log::warn!("switch account: call settings not kept: {error}");
        }
    }

    /// The switch did not work out: everything has its name again.
    fn put_back(&self, context: TeamsContext) {
        for aside in self.account_paths(context, ASIDE).unwrap_or_default() {
            let original = without_suffix(&aside, ASIDE);
            if let Err(error) = remove(&original).and_then(|()| std::fs::rename(&aside, &original))
            {
                log::warn!("switch account: {} not put back: {error}", aside.display());
            }
        }
    }

    fn delete_aside(&self, context: TeamsContext) -> io::Result<()> {
        let mut result = Ok(());
        for aside in self.account_paths(context, ASIDE)? {
            if let Err(error) = remove(&aside) {
                result = Err(io::Error::other(format!("{}: {error}", aside.display())));
            }
        }
        result
    }

    /// What is there of the account, by its name plus `suffix`: the sign-in browser's profiles,
    /// then its files in the data folder.
    fn account_paths(&self, context: TeamsContext, suffix: &str) -> io::Result<Vec<PathBuf>> {
        let mut paths = self.profiles(context, suffix);
        let entries = match std::fs::read_dir(&self.data_dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(paths),
            Err(error) => return Err(error),
        };
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_str().and_then(|name| name.strip_suffix(suffix));
            if name.is_some_and(|name| is_account_file(context, name)) {
                paths.push(entry.path());
            }
        }
        Ok(paths)
    }

    fn profiles(&self, context: TeamsContext, suffix: &str) -> Vec<PathBuf> {
        let mut paths = Vec::new();
        for engine in ["chrome", "firefox"] {
            let profile = crate::paths::browser_profile(engine, context);
            for companion in ["", ".mode", ".mcas"] {
                paths.push(self.data_root.join(format!("{profile}{companion}{suffix}")));
            }
            let folders = self.browser_folders.iter();
            paths.extend(folders.map(|folder| folder.join(format!("{profile}{suffix}"))));
        }
        paths.retain(|path| path.symlink_metadata().is_ok());
        paths
    }
}

/// A file or folder in the data folder that goes with the account. The others stay: the other
/// kind of account's, the call backgrounds and `account-context.json`, which is written anew.
fn is_account_file(context: TeamsContext, name: &str) -> bool {
    if name == OPENED_PICTURES || name == context.image_directory() {
        return true;
    }
    let is_journal = |rest: &str| matches!(rest, "" | "-wal" | "-shm" | "-journal");
    match context {
        TeamsContext::Personal => name.strip_prefix(PERSONAL_DATABASE).is_some_and(is_journal),
        TeamsContext::Work => {
            // `cache-<tenant id>.sqlite3` of the guest organizations.
            let guest = name
                .strip_prefix("cache-")
                .and_then(|rest| rest.split_once(".sqlite3"))
                .is_some_and(|(tenant, rest)| {
                    crate::orgs::is_tenant_id(tenant) && is_journal(rest)
                });
            name == ORGS_FILE || guest || name.strip_prefix(HOME_DATABASE).is_some_and(is_journal)
        }
    }
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

fn without_suffix(path: &Path, suffix: &str) -> PathBuf {
    let name = path.to_string_lossy();
    PathBuf::from(name.strip_suffix(suffix).unwrap_or(&name))
}

/// Deletes a file, a folder with all in it, or a link, but never what a link leads to.
fn remove(path: &Path) -> io::Result<()> {
    let result = match path.symlink_metadata() {
        Ok(metadata) if metadata.is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => std::fs::remove_file(path),
        Err(error) => Err(error),
    };
    match result {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{PermissionsExt, symlink};

    use super::*;

    const TENANT: &str = "8d5f1a2b-0000-4000-8000-00000000c0de";

    fn kept(names: &[&str], typed: Option<&str>) -> Kept {
        Kept {
            names: names.iter().map(|name| (*name).to_owned()).collect(),
            typed: typed.map(str::to_owned),
            traces: true,
        }
    }

    #[test]
    fn the_same_account_opens_by_either_name_in_any_case() {
        let ada = kept(
            &["Ada.Lovelace@contoso.example", "alovelace@contoso.example"],
            None,
        );
        for email in [
            " ada.lovelace@Contoso.example ",
            "ALOVELACE@contoso.example",
        ] {
            assert_eq!(
                plan(Some(RealmKind::Work), &ada, &Kept::default(), email),
                Plan::Open(TeamsContext::Work)
            );
            // Offline too: the account is on this computer.
            assert_eq!(
                plan(None, &ada, &Kept::default(), email),
                Plan::Open(TeamsContext::Work)
            );
        }
    }

    #[test]
    fn another_email_asks_and_names_the_account_that_goes() {
        let ada = kept(&["ada@contoso.example"], None);
        let personal = kept(&["ada@outlook.example"], None);
        let of = |realm, email| plan(realm, &ada, &personal, email);
        assert_eq!(
            of(Some(RealmKind::Work), "bob@contoso.example"),
            Plan::Ask(TeamsContext::Work, Some("ada@contoso.example".into()))
        );
        assert_eq!(
            of(Some(RealmKind::Personal), "bob@outlook.example"),
            Plan::Ask(TeamsContext::Personal, Some("ada@outlook.example".into()))
        );
        // Nothing is removed for an email nobody could look up.
        assert_eq!(of(None, "bob@contoso.example"), Plan::NoAnswer);
        // Microsoft does not know every personal domain, the kept sign-in does.
        assert_eq!(
            of(Some(RealmKind::Unknown), "ada@outlook.example"),
            Plan::Open(TeamsContext::Personal)
        );
    }

    #[test]
    fn the_other_kind_of_account_is_not_in_the_way() {
        let ada = kept(&["ada@contoso.example"], None);
        assert_eq!(
            plan(
                Some(RealmKind::Personal),
                &ada,
                &Kept::default(),
                "ada@outlook.example"
            ),
            Plan::Open(TeamsContext::Personal)
        );
    }

    #[test]
    fn an_account_nobody_can_name_is_asked_about() {
        let unknown = kept(&[], None);
        let work = |kept: &Kept, email| plan(Some(RealmKind::Work), kept, &Kept::default(), email);
        assert_eq!(
            work(&unknown, "ada@contoso.example"),
            Plan::Ask(TeamsContext::Work, None)
        );
        // Typed before, not signed in yet: the same email goes on with that sign-in.
        let started = kept(&[], Some("ada@contoso.example"));
        assert_eq!(
            work(&started, "Ada@contoso.example"),
            Plan::Open(TeamsContext::Work)
        );
        assert_eq!(
            work(&started, "bob@contoso.example"),
            Plan::Ask(TeamsContext::Work, None)
        );
        // Once somebody signed in, the typed email names nobody.
        let other = kept(&["cleo@contoso.example"], Some("ada@contoso.example"));
        assert_eq!(
            work(&other, "ada@contoso.example"),
            Plan::Ask(TeamsContext::Work, Some("cleo@contoso.example".into()))
        );
        assert_eq!(
            work(&Kept::default(), "ada@contoso.example"),
            Plan::Open(TeamsContext::Work)
        );
    }

    /// A made-up home folder with a work and a personal account and their neighbours.
    struct Home {
        folder: tempfile::TempDir,
        places: Places,
    }

    impl Home {
        fn new() -> Home {
            let folder = tempfile::tempdir().unwrap();
            let root = folder.path().join("share");
            let flatpak = folder.path().join("flatpak/data");
            let home = Home {
                places: Places {
                    data_dir: root.join("conflux"),
                    data_root: root,
                    browser_folders: vec![flatpak],
                },
                folder,
            };
            for file in WORK_FILES.iter().chain(&OTHER_FILES) {
                home.write(file);
            }
            let store = Store::open(&home.places.database(TeamsContext::Work)).unwrap();
            store.set_meta("me_email", "ada@contoso.example").unwrap();
            store
                .set_meta("me_upn", "alovelace@contoso.example")
                .unwrap();
            store.set_meta("call_mic", "usb").unwrap();
            let guest = home.path(&format!("share/conflux/cache-{TENANT}.sqlite3"));
            let guest = Store::open(&guest).unwrap();
            guest
                .set_meta("me_email", "ada_ext@fabrikam.example")
                .unwrap();
            AccountContext::default()
                .save(&home.path("share/conflux/account-context.json"))
                .unwrap();
            home
        }

        fn path(&self, name: &str) -> PathBuf {
            self.folder.path().join(name)
        }

        fn write(&self, name: &str) {
            let path = self.path(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "x").unwrap();
        }

        fn request(&self) {
            self.places
                .request(TeamsContext::Work, " bob@contoso.example ")
                .unwrap();
        }

        /// Bob's sign-in is next: nothing of Ada's is left and everything else is.
        fn assert_switched(&self) {
            for file in WORK_FILES {
                assert!(!self.path(file).exists(), "{file} is still there");
            }
            for file in OTHER_FILES {
                assert!(self.path(file).exists(), "{file} is gone");
            }
            let left = files(self.folder.path());
            assert!(!left.iter().any(|name| name.contains(ASIDE)), "{left:?}");
            assert!(!self.path("share/conflux/switch-account.json").exists());
            let kept = self.places.kept(TeamsContext::Work);
            assert_eq!(kept.names, Vec::<String>::new());
            assert_eq!(kept.typed.as_deref(), Some("bob@contoso.example"));
            let store = Store::open(&self.places.database(TeamsContext::Work)).unwrap();
            assert_eq!(store.meta("call_mic").unwrap().as_deref(), Some("usb"));
        }

        fn assert_untouched(&self, before: &[String]) {
            assert_eq!(files(self.folder.path()), before);
            let kept = self.places.kept(TeamsContext::Work);
            assert_eq!(
                kept.names,
                ["ada@contoso.example", "alovelace@contoso.example"]
            );
        }
    }

    /// Everything under `folder`, but SQLite's journals, which come and go with a reader.
    fn files(folder: &Path) -> Vec<String> {
        let mut found = Vec::new();
        let mut folders = vec![folder.to_path_buf()];
        while let Some(next) = folders.pop() {
            for entry in std::fs::read_dir(next).unwrap().flatten() {
                if entry.file_type().unwrap().is_dir() {
                    folders.push(entry.path());
                }
                let name = entry.path().to_string_lossy().into_owned();
                if !name.contains("-wal") && !name.contains("-shm") {
                    found.push(name);
                }
            }
        }
        found.sort();
        found
    }

    const WORK_FILES: [&str; 8] = [
        "share/conflux/orgs.json",
        "share/conflux/images/one.png",
        "share/conflux/opened-pictures/one.png",
        "share/conflux/cache-8d5f1a2b-0000-4000-8000-00000000c0de.sqlite3-journal",
        "share/conflux-chrome/Default/Cookies",
        "share/conflux-chrome.mode",
        "share/conflux-chrome.mcas",
        "flatpak/data/conflux-firefox/cookies.sqlite",
    ];
    const OTHER_FILES: [&str; 14] = [
        "share/conflux/cache-personal.sqlite3-journal",
        "share/conflux/images-personal/one.png",
        "share/conflux/call-backgrounds/beach.jpg",
        "share/conflux/cache-notes.sqlite3",
        "share/conflux/notes.txt",
        "share/conflux-chrome-personal/Default/Cookies",
        "share/conflux-chrome-personal.mode",
        "share/conflux-work/cache.sqlite3",
        "share/conflux-work-chrome/Default/Cookies",
        "share/rusty-teams/cache.sqlite3",
        "share/rusty-teams-chrome/Default/Cookies",
        "config/google-chrome/Default/Cookies",
        "flatpak/data/chrome/Default/Cookies",
        "Downloads/report.pdf",
    ];

    #[test]
    fn only_the_old_accounts_files_go() {
        let home = Home::new();
        let work = home.places.kept(TeamsContext::Work);
        assert!(work.is("Ada@contoso.example") && work.is("alovelace@contoso.example"));
        home.request();
        home.places.finish().unwrap();
        home.assert_switched();
        // The next start has nothing left to do.
        home.places.finish().unwrap();
        home.assert_switched();
    }

    #[test]
    fn a_personal_account_goes_alone() {
        let home = Home::new();
        let personal = home.places.database(TeamsContext::Personal);
        let store = Store::open(&personal).unwrap();
        store
            .set_meta(PERSONAL_NAME, "ada@outlook.example")
            .unwrap();
        drop(store);
        assert!(
            home.places
                .kept(TeamsContext::Personal)
                .is("ada@outlook.example")
        );
        home.places
            .request(TeamsContext::Personal, "bob@outlook.example")
            .unwrap();
        home.places.finish().unwrap();
        assert!(!personal.exists());
        assert!(!home.path("share/conflux/images-personal").exists());
        assert!(!home.path("share/conflux-chrome-personal").exists());
        assert!(home.path("share/conflux-chrome/Default/Cookies").exists());
        assert!(
            home.places
                .kept(TeamsContext::Work)
                .is("ada@contoso.example")
        );
        assert!(
            home.places
                .kept(TeamsContext::Personal)
                .is("bob@outlook.example")
        );
    }

    #[test]
    fn what_a_link_leads_to_stays() {
        let home = Home::new();
        home.write("elsewhere/images/mine.png");
        home.write("elsewhere/profile/mine");
        let images = home.path("share/conflux/images");
        std::fs::remove_dir_all(&images).unwrap();
        symlink(home.path("elsewhere/images"), &images).unwrap();
        symlink(
            home.path("elsewhere/profile"),
            home.path("share/conflux-firefox"),
        )
        .unwrap();
        symlink(
            home.path("elsewhere"),
            home.path("share/conflux-chrome/Default/link"),
        )
        .unwrap();
        home.request();
        home.places.finish().unwrap();
        home.assert_switched();
        assert!(images.symlink_metadata().is_err());
        assert!(
            home.path("share/conflux-firefox")
                .symlink_metadata()
                .is_err()
        );
        assert!(home.path("elsewhere/images/mine.png").exists());
        assert!(home.path("elsewhere/profile/mine").exists());
    }

    #[test]
    fn a_start_goes_on_where_the_last_one_was_killed() {
        // After any number of renames.
        let count = {
            let home = Home::new();
            home.places
                .account_paths(TeamsContext::Work, "")
                .unwrap()
                .len()
        };
        for killed_after in 0..=count {
            let home = Home::new();
            home.request();
            let targets = home.places.account_paths(TeamsContext::Work, "").unwrap();
            for target in targets.iter().take(killed_after) {
                std::fs::rename(target, with_suffix(target, ASIDE)).unwrap();
            }
            home.places.finish().unwrap();
            home.assert_switched();
        }
        // With the new cache made, but the request still open.
        let home = Home::new();
        home.request();
        let path = home.places.data_dir.join(REQUEST_FILE);
        let request = Request::load(&path).unwrap().unwrap();
        home.places.replace(&mut request.clone(), &path).unwrap();
        request.save(&path).unwrap();
        home.places.finish().unwrap();
        home.assert_switched();
    }

    #[test]
    fn a_failed_switch_leaves_the_old_account_whole() {
        let home = Home::new();
        let before = files(home.folder.path());
        home.request();
        // Nothing can be renamed in the Flatpak browser's folder.
        let locked = home.path("flatpak/data");
        let mode = |mode| std::fs::set_permissions(&locked, PermissionsExt::from_mode(mode));
        mode(0o555).unwrap();
        let result = home.places.finish();
        mode(0o755).unwrap();
        assert!(result.is_err());
        home.assert_untouched(&before);
        let saved = AccountContext::load(&home.places.data_dir.join(CONTEXT_FILE));
        assert_eq!(saved, AccountContext::default());
        // It is not tried again unasked.
        home.places.finish().unwrap();
        home.assert_untouched(&before);
    }

    #[test]
    fn what_cannot_be_deleted_waits_and_the_new_account_stays() {
        let home = Home::new();
        home.request();
        let locked = home.path("share/conflux-chrome/Default");
        std::fs::set_permissions(&locked, PermissionsExt::from_mode(0o555)).unwrap();
        home.places.finish().unwrap();
        let locked = home.path("share/conflux-chrome.removed/Default");
        assert!(locked.exists());
        // Bob signs in; the next start deletes only what is left of Ada.
        let database = home.places.database(TeamsContext::Work);
        let store = Store::open(&database).unwrap();
        store.set_meta("me_email", "bob@contoso.example").unwrap();
        drop(store);
        home.write("share/conflux-chrome/Default/Cookies");
        // Another switch waits for the names.
        let again = home
            .places
            .request(TeamsContext::Work, "cleo@contoso.example");
        assert!(again.is_err());
        std::fs::set_permissions(&locked, PermissionsExt::from_mode(0o755)).unwrap();
        home.places.finish().unwrap();
        assert!(!home.path("share/conflux-chrome.removed").exists());
        assert!(home.path("share/conflux-chrome/Default/Cookies").exists());
        assert!(
            home.places
                .kept(TeamsContext::Work)
                .is("bob@contoso.example")
        );
        assert!(!home.places.data_dir.join(REQUEST_FILE).exists());
    }

    #[test]
    fn another_conflux_accounts_folder_is_not_taken_for_a_profile() {
        let home = Home::new();
        // `--account chrome`.
        home.write("share/conflux-chrome/cache.sqlite3");
        let before = files(home.folder.path());
        home.request();
        assert!(home.places.finish().is_err());
        home.assert_untouched(&before);
    }

    #[test]
    fn a_request_nobody_can_read_removes_nothing() {
        let home = Home::new();
        let before = files(home.folder.path());
        std::fs::write(home.places.data_dir.join(REQUEST_FILE), "{\"context\":").unwrap();
        assert!(home.places.finish().is_err());
        home.assert_untouched(&before);
    }
}
