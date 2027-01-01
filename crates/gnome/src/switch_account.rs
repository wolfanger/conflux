//! Switch Account to another email: which account is signed in here, and taking it off this
//! computer first, else its cache and its sign-in browser profile open it again whatever was
//! typed. After Rusty Teams' `sign_out.rs` and `work_sign_out.rs` (#617, #1466).
//!
//! The confirmed request is written to the account's folder and the app restarts; the removal runs
//! at the start, before the cache or the browser opens, so a start after a crash goes on with it.
//! (SQLite deletes a cache's journal by its name when the last connection closes: removing and
//! creating a cache under open connections could take the new one's.) Everything is renamed first
//! and deleted after: when something cannot be renamed all of it goes back and the old account
//! stays, and what cannot be deleted is no longer in the way of the new one. A failed switch is
//! over: nothing is deleted later without a new yes, and what could not go back at once goes back
//! at the next start ([`Step`] tells that from what is left to delete).

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use chrono::{Duration, Utc};
use serde::{Deserialize, Serialize};
use session::RealmKind;
use store::Store;

use crate::account::{AccountContext, CONTEXT_FILE, PERSONAL_DATABASE, TeamsContext};
use crate::i18n::{gettext, tr};
use crate::orgs::{HOME_DATABASE, ORGS_FILE};

const REQUEST_FILE: &str = "switch-account.json";
/// Added to the name of what is about to be deleted.
const ASIDE: &str = ".removed";
/// Added by SQLite to a database's name for the files that go with it.
const JOURNALS: [&str; 3] = ["-wal", "-shm", "-journal"];
/// An engine numbers its calls from 1 in every run, so a missed call's notification has one of these numbers.
const RINGS: std::ops::Range<u64> = 1..200;
/// More than the calendar's cache keeps, in days, before and after today.
const CACHED_MEETINGS: i64 = 400;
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
    /// Another account has to go first, by its names; none when nothing says whose the data is.
    Ask(TeamsContext, Vec<String>),
    /// Microsoft does not know whether it is a work or a personal account: only the user does.
    AskKind,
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
        Some(RealmKind::Unknown) if !work.is(email) && (work.traces || personal.traces) => {
            return Plan::AskKind;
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
        Plan::Ask(context, kept.names.clone())
    }
}

/// What the next start does with the renamed files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Step {
    /// The old account goes.
    Remove,
    /// It is out of the way for good: only its renamed files are left to delete.
    Delete,
    /// The switch failed, and some of its files still have to get their names back.
    PutBack,
}

/// The confirmed switch, for the next start.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Request {
    /// Whose account goes, and what `email` signs in to.
    context: TeamsContext,
    email: String,
    /// The names of the account the user agreed to remove; none when nobody could tell.
    names: Vec<String>,
    /// The app's own settings, which are kept in the account's cache. Empty once the new cache
    /// has them.
    settings: BTreeMap<String, String>,
    step: Step,
}

impl Request {
    /// `None` also for the empty file that [`Places::give_up`] can leave.
    fn load(path: &Path) -> io::Result<Option<Request>> {
        match std::fs::read(path) {
            Ok(bytes) if bytes.is_empty() => Ok(None),
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map(Some)
                .map_err(io::Error::other),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn to_bytes(&self) -> io::Result<Vec<u8>> {
        serde_json::to_vec(self).map_err(io::Error::other)
    }

    /// Whole or not at all: the start after a crash relies on it.
    fn save(&self, path: &Path) -> io::Result<()> {
        let staged = staged(path);
        // Made anew, not through a link that has its name.
        remove(&staged)?;
        crate::paths::write_private(&staged, &self.to_bytes()?)?;
        std::fs::File::open(&staged)?.sync_all()?;
        std::fs::rename(&staged, path)
    }
}

fn staged(path: &Path) -> PathBuf {
    path.with_extension("new")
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

    /// The names of the account in the home cache; none without a cache or a sign-in.
    fn names(&self, context: TeamsContext) -> store::Result<Vec<String>> {
        let database = self.database(context);
        if !database.is_file() {
            return Ok(Vec::new());
        }
        let store = Store::open(&database)?;
        let keys: &[&str] = match context {
            TeamsContext::Work => &WORK_NAMES,
            TeamsContext::Personal => &[PERSONAL_NAME],
        };
        let mut names = Vec::new();
        for key in keys {
            names.extend(store.meta(key)?.filter(|name| !name.trim().is_empty()));
        }
        Ok(names)
    }

    /// Who the home cache says is signed in: a guest organization is the same account.
    pub fn kept(&self, context: TeamsContext) -> Kept {
        let is_trace = |path: &PathBuf| !path.ends_with(OPENED_PICTURES);
        // Unlisted, something may be there: the user is asked.
        let traces = self
            .account_paths(context, "")
            .map_or(true, |paths| paths.iter().any(is_trace));
        let names = self.names(context).unwrap_or_else(|error| {
            log::warn!("switch account: the cache does not say whose it is: {error}");
            Vec::new()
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

    /// Every notification the account can have shown, also in an earlier run: GNOME keeps them
    /// until the user or the app takes them away.
    pub fn notification_ids(&self, context: TeamsContext) -> Vec<String> {
        let mut ids = Vec::new();
        if context.capabilities().calls {
            ids.extend(RINGS.map(crate::ui::call::ring_notification_id));
        }
        let now = Utc::now();
        let days = Duration::days(CACHED_MEETINGS);
        for path in self.account_paths(context, "").unwrap_or_default() {
            if !path.extension().is_some_and(|end| end == "sqlite3") {
                continue;
            }
            let Ok(store) = Store::open(&path) else {
                continue;
            };
            if let Ok(sidebar) = store.sidebar() {
                let chats = sidebar.chats.iter().map(|chat| &chat.id);
                let channels = sidebar.teams.iter().flat_map(|team| {
                    let shown = team.channels.iter().map(|channel| &channel.id);
                    shown.chain(&team.hidden_channel_ids)
                });
                let conversations = chats.chain(channels);
                ids.extend(conversations.flat_map(|id| {
                    use crate::ui::window::{mention_notification_id, notification_id};
                    [notification_id(id), mention_notification_id(id)]
                }));
            }
            let events = store.cached_calendar_events(now - days, now + days);
            ids.extend(events.unwrap_or_default().iter().filter_map(|payload| {
                let event = serde_json::from_str(payload).ok()?;
                Some(crate::ui::calendar::notification_id(&event))
            }));
        }
        ids
    }

    /// Writes down what the next start does: `names` is the account the user agreed to remove.
    /// Nothing of it changes before that.
    pub fn request(
        &self,
        context: TeamsContext,
        names: Vec<String>,
        email: &str,
    ) -> io::Result<()> {
        let path = self.data_dir.join(REQUEST_FILE);
        // What an earlier switch could not delete has the names this one needs.
        if let Ok(Some(earlier)) = Request::load(&path) {
            match earlier.step {
                Step::Delete => self.delete_aside(earlier.context)?,
                // The other kind of account's files would lose the note that they go back.
                Step::PutBack if earlier.context != context => {
                    return Err(come_back(io::Error::other(gettext(
                        "An earlier switch did not finish",
                    ))));
                }
                Step::PutBack | Step::Remove => {}
            }
        }
        self.delete_aside(context)?;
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
            names,
            settings,
            step: Step::Remove,
        }
        .save(&path)
    }

    /// At the start, before anything of the account opens: does what [`Places::request`] left.
    /// An error means that the old account is still there. Where some of it is not back yet, the
    /// message says how to get it.
    pub fn finish(&self) -> io::Result<()> {
        let path = self.data_dir.join(REQUEST_FILE);
        if let Err(error) = remove(&staged(&path)) {
            log::warn!("switch account: unfinished request not removed: {error}");
        }
        let mut request = match Request::load(&path) {
            Ok(Some(request)) => request,
            Ok(None) => {
                if let Err(error) = remove(&path) {
                    log::warn!("switch account: empty request not removed: {error}");
                }
                return Ok(());
            }
            // Nothing says what was confirmed.
            Err(error) => return Err(self.give_up(error)),
        };
        if request.step == Step::PutBack {
            if !self.put_rest_back(&request) {
                let error = gettext("Some files of the account could not be put back");
                return Err(come_back(io::Error::other(error)));
            }
            if let Err(error) = remove(&path) {
                log::warn!("switch account: request not removed: {error}");
            }
            return Ok(());
        }
        if request.step == Step::Remove {
            if let Err(error) = self.confirm(&request) {
                return Err(self.give_up(error));
            }
            let context_path = self.data_dir.join(CONTEXT_FILE);
            let context_before = std::fs::read(&context_path).ok();
            if let Err(error) = self.replace(&mut request, &path) {
                let whole = self.put_back(request.context);
                let restored = match context_before {
                    Some(bytes) => crate::paths::write_private(&context_path, &bytes),
                    None => remove(&context_path),
                };
                if let Err(error) = restored {
                    log::warn!("switch account: {CONTEXT_FILE} not put back: {error}");
                }
                if whole {
                    return Err(self.give_up(error));
                }
                request.step = Step::PutBack;
                // Where the folder takes no new file, the one that is there says it.
                let noted = request
                    .save(&path)
                    .or_else(|_| crate::paths::write_private(&path, &request.to_bytes()?));
                if let Err(error) = noted {
                    log::warn!("switch account: request not updated: {error}");
                }
                return Err(come_back(error));
            }
            log::info!("switch account: the earlier account is removed from this computer");
        }
        if !request.settings.is_empty() {
            self.keep_settings(&request);
            // Only once: from now on they are the new account's to change.
            request.settings.clear();
            if let Err(error) = request.save(&path) {
                log::warn!("switch account: request not updated: {error}");
            }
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

    /// Whether the account that is here is the one the user agreed to remove; the error says why
    /// not.
    fn confirm(&self, request: &Request) -> io::Result<()> {
        let another = || {
            io::Error::other(gettext(
                "the account on this computer is not the one you chose to remove",
            ))
        };
        let database = self.database(request.context);
        if is_aside(&database) {
            // Killed after the old cache was moved. Names in a new one: somebody signed in since.
            return match self.names(request.context) {
                Ok(names) if !names.is_empty() => Err(another()),
                _ => Ok(()),
            };
        }
        // Killed between the cache's journal, which moves first, and the cache: opened without
        // its journal it would lose messages.
        if JOURNALS
            .iter()
            .any(|journal| is_aside(&with_suffix(&database, journal)))
        {
            return Ok(());
        }
        match self.names(request.context) {
            Ok(names) if names == request.names => Ok(()),
            Ok(_) => Err(another()),
            // It could not be opened for the question either, which said so.
            Err(_) if request.names.is_empty() => Ok(()),
            Err(error) => Err(io::Error::other(tr!(
                "could not check whose account is on this computer: {error}",
                error = error,
            ))),
        }
    }

    /// A switch that did not work out is over, or a later start would delete the account unasked.
    /// Where the folder does not let the request go, it is emptied.
    fn give_up(&self, error: io::Error) -> io::Error {
        let path = self.data_dir.join(REQUEST_FILE);
        let dropped = remove(&path).or_else(|_| {
            let file = std::fs::OpenOptions::new().write(true).open(&path)?;
            file.set_len(0)
        });
        match dropped {
            Ok(()) => error,
            Err(left) => {
                log::warn!("switch account: request not removed: {left}");
                io::Error::other(tr!(
                    "{error}. {app} will try again at the next start.",
                    error = error,
                    app = crate::APP_NAME,
                ))
            }
        }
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
        AccountContext {
            context,
            account_key: request.email.clone(),
        }
        .save(&self.data_dir.join(CONTEXT_FILE))?;
        request.step = Step::Delete;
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

    /// The switch did not work out: everything gets its name again. Whether all of it has it.
    fn put_back(&self, context: TeamsContext) -> bool {
        // The journals of a cache move before it, so one beside a moved cache is a newer cache's:
        // SQLite would write it into the old one.
        for path in self.account_paths(context, "").unwrap_or_default() {
            let newer = database_of(&path).is_some_and(|database| is_aside(&database));
            if newer && let Err(error) = remove(&path) {
                log::warn!("switch account: {} not removed: {error}", path.display());
            }
        }
        // A cache comes back before its journals: killed in between, those still have theirs.
        let Ok(asides) = self.account_paths(context, ASIDE) else {
            return false;
        };
        let mut whole = true;
        for aside in asides.iter().rev() {
            let original = without_suffix(aside, ASIDE);
            if let Err(error) = remove(&original).and_then(|()| std::fs::rename(aside, &original)) {
                log::warn!("switch account: {} not put back: {error}", aside.display());
                whole = false;
            }
        }
        whole
    }

    /// A start after [`Places::put_back`] left something. The app ran in between: what it made
    /// without the old cache goes, unless somebody signed in there. Beside the old cache only what
    /// is missing comes back, but no journal: the cache was written without it. With another
    /// account here everything stays as it is.
    fn put_rest_back(&self, request: &Request) -> bool {
        let names = self.names(request.context);
        if is_aside(&self.database(request.context)) {
            return match names {
                Ok(names) if !names.is_empty() => true,
                _ => self.put_back(request.context),
            };
        }
        let same = match names {
            Ok(names) => names == request.names,
            Err(_) => request.names.is_empty(),
        };
        if !same {
            return true;
        }
        let Ok(asides) = self.account_paths(request.context, ASIDE) else {
            return false;
        };
        let mut whole = true;
        for aside in asides {
            let original = without_suffix(&aside, ASIDE);
            if original.symlink_metadata().is_ok() || database_of(&original).is_some() {
                continue;
            }
            if let Err(error) = std::fs::rename(&aside, &original) {
                log::warn!("switch account: {} not put back: {error}", aside.display());
                whole = false;
            }
        }
        whole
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
    /// then its files in the data folder, each database after its journals.
    fn account_paths(&self, context: TeamsContext, suffix: &str) -> io::Result<Vec<PathBuf>> {
        let mut paths = self.profiles(context, suffix);
        let entries = match std::fs::read_dir(&self.data_dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(paths),
            Err(error) => return Err(error),
        };
        let mut names = Vec::new();
        for entry in entries {
            let name = entry?.file_name();
            let name = name.to_str().and_then(|name| name.strip_suffix(suffix));
            names.extend(
                name.filter(|name| is_account_file(context, name))
                    .map(str::to_owned),
            );
        }
        names.sort_by(|a, b| b.cmp(a));
        let files = names.iter().map(|name| format!("{name}{suffix}"));
        paths.extend(files.map(|name| self.data_dir.join(name)));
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
    let is_journal = |rest: &str| rest.is_empty() || JOURNALS.contains(&rest);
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

fn is_aside(path: &Path) -> bool {
    with_suffix(path, ASIDE).symlink_metadata().is_ok()
}

/// The database whose journal `path` is.
fn database_of(path: &Path) -> Option<PathBuf> {
    let database = JOURNALS.iter().map(|journal| without_suffix(path, journal));
    database.into_iter().find(|database| database != path)
}

/// The files that did not go back do at the next start.
fn come_back(error: io::Error) -> io::Error {
    io::Error::other(tr!(
        "{error}. Quit {app} and start it again to get the account back.",
        error = error,
        app = crate::APP_NAME,
    ))
}

/// `path` itself when its name does not end in `suffix`.
fn without_suffix(path: &Path, suffix: &str) -> PathBuf {
    let name = path.file_name().and_then(|name| name.to_str());
    match name.and_then(|name| name.strip_suffix(suffix)) {
        Some(name) => path.with_file_name(name),
        None => path.to_owned(),
    }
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
            Plan::Ask(TeamsContext::Work, vec!["ada@contoso.example".into()])
        );
        assert_eq!(
            of(Some(RealmKind::Personal), "bob@outlook.example"),
            Plan::Ask(TeamsContext::Personal, vec!["ada@outlook.example".into()])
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
    fn an_email_microsoft_cannot_place_never_removes_the_wrong_kind() {
        let unknown = |work: &Kept, personal: &Kept, email| {
            plan(Some(RealmKind::Unknown), work, personal, email)
        };
        let ada = kept(&["ada@contoso.example"], None);
        let nobody = Kept::default();
        for (work, personal) in [(&ada, &nobody), (&nobody, &ada), (&ada, &ada)] {
            assert_eq!(unknown(work, personal, "bob@bob.example"), Plan::AskKind);
        }
        // Whose account is here needs no question, nor does a first start.
        assert_eq!(
            unknown(&ada, &nobody, "ada@contoso.example"),
            Plan::Open(TeamsContext::Work)
        );
        assert_eq!(
            unknown(&nobody, &nobody, "bob@bob.example"),
            Plan::Open(TeamsContext::Work)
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
            Plan::Ask(TeamsContext::Work, Vec::new())
        );
        // Typed before, not signed in yet: the same email goes on with that sign-in.
        let started = kept(&[], Some("ada@contoso.example"));
        assert_eq!(
            work(&started, "Ada@contoso.example"),
            Plan::Open(TeamsContext::Work)
        );
        assert_eq!(
            work(&started, "bob@contoso.example"),
            Plan::Ask(TeamsContext::Work, Vec::new())
        );
        // Once somebody signed in, the typed email names nobody.
        let other = kept(&["cleo@contoso.example"], Some("ada@contoso.example"));
        assert_eq!(
            work(&other, "ada@contoso.example"),
            Plan::Ask(TeamsContext::Work, vec!["cleo@contoso.example".into()])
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
            let names = self.places.kept(TeamsContext::Work).names;
            self.places
                .request(TeamsContext::Work, names, " bob@contoso.example ")
                .unwrap();
        }

        fn lock(&self, folder: &str, mode: u32) {
            std::fs::set_permissions(self.path(folder), PermissionsExt::from_mode(mode)).unwrap();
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
        let names = vec!["ada@outlook.example".to_owned()];
        home.places
            .request(TeamsContext::Personal, names, "bob@outlook.example")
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
    fn a_failed_switch_in_a_locked_folder_deletes_nothing_later() {
        // Whose account it is is known, or not: then the switch gets as far as the renames.
        for named in [true, false] {
            let home = Home::new();
            if !named {
                std::fs::remove_file(home.places.database(TeamsContext::Work)).unwrap();
            }
            let context = std::fs::read(home.path("share/conflux/account-context.json")).unwrap();
            let request = home.places.data_dir.join(REQUEST_FILE);
            home.request();
            let before = files(home.folder.path());
            home.lock("share/conflux", 0o555);
            assert!(home.places.finish().is_err());
            home.lock("share/conflux", 0o755);
            assert_eq!(files(home.folder.path()), before);
            assert_eq!(std::fs::read(&request).unwrap(), b"");
            // The folder can be written again: still nothing goes without a new yes.
            home.places.finish().unwrap();
            assert!(!request.exists());
            let left: Vec<_> = before
                .into_iter()
                .filter(|name| !name.ends_with(REQUEST_FILE))
                .collect();
            assert_eq!(files(home.folder.path()), left);
            assert_eq!(
                std::fs::read(home.path("share/conflux/account-context.json")).unwrap(),
                context
            );
        }
    }

    /// Everything of the work account but its request is renamed, and the switch has failed.
    fn left_aside(home: &Home) -> PathBuf {
        home.request();
        for path in home.places.account_paths(TeamsContext::Work, "").unwrap() {
            std::fs::rename(&path, with_suffix(&path, ASIDE)).unwrap();
        }
        let path = home.places.data_dir.join(REQUEST_FILE);
        let mut request = Request::load(&path).unwrap().unwrap();
        request.step = Step::PutBack;
        request.save(&path).unwrap();
        path
    }

    #[test]
    fn what_could_not_go_back_goes_back_at_the_next_start() {
        let home = Home::new();
        let before = files(home.folder.path());
        home.request();
        // A start was killed after the first rename, and what is in the place of the profile now
        // can't be deleted: neither the switch nor the way back works.
        let profile = home.path("share/conflux-chrome");
        std::fs::rename(&profile, with_suffix(&profile, ASIDE)).unwrap();
        home.write("share/conflux-chrome/Default/Cookies");
        home.lock("share/conflux-chrome/Default", 0o555);
        let error = home.places.finish().unwrap_err().to_string();
        assert!(
            error.contains("start it again to get the account back"),
            "{error}"
        );
        home.lock("share/conflux-chrome/Default", 0o755);
        std::fs::remove_dir_all(&profile).unwrap();
        // A guest organization's cache ran without this journal meanwhile: it must not get it.
        let journal = home.path(&format!("share/conflux/cache-{TENANT}.sqlite3-wal"));
        remove(&journal).unwrap();
        std::fs::write(with_suffix(&journal, ASIDE), "old").unwrap();
        home.places.finish().unwrap();
        assert!(profile.join("Default/Cookies").exists());
        assert!(!journal.exists());
        std::fs::remove_file(with_suffix(&journal, ASIDE)).unwrap();
        home.assert_untouched(&before);
    }

    #[test]
    fn a_cache_that_was_left_aside_replaces_one_nobody_signed_in_to() {
        let home = Home::new();
        let before = files(home.folder.path());
        left_aside(&home);
        // The app ran without it.
        drop(Store::open(&database_in(&home)).unwrap());
        home.write("share/conflux-chrome/Default/Cookies");
        home.places.finish().unwrap();
        home.assert_untouched(&before);
    }

    #[test]
    fn nothing_goes_back_into_another_account() {
        for cache_is_back in [false, true] {
            let home = Home::new();
            let request = left_aside(&home);
            let database = database_in(&home);
            if cache_is_back {
                for path in home
                    .places
                    .account_paths(TeamsContext::Work, ASIDE)
                    .unwrap()
                {
                    let original = without_suffix(&path, ASIDE);
                    if original == database || database_of(&original).as_ref() == Some(&database) {
                        std::fs::rename(&path, &original).unwrap();
                    }
                }
            }
            let store = Store::open(&database).unwrap();
            store.set_meta("me_email", "cleo@contoso.example").unwrap();
            drop(store);
            home.places.finish().unwrap();
            assert!(!request.exists());
            assert!(
                home.places
                    .kept(TeamsContext::Work)
                    .is("cleo@contoso.example")
            );
            assert!(!home.path("share/conflux/orgs.json").exists());
            assert!(home.path("share/conflux/orgs.json.removed").exists());
        }
    }

    #[test]
    fn what_was_confirmed_to_go_never_comes_back() {
        let home = Home::new();
        home.request();
        let old = "flatpak/data/conflux-firefox";
        home.lock(old, 0o555);
        // The new account has no such profile, so nothing is in its place.
        for _ in 0..2 {
            home.places.finish().unwrap();
            assert!(!home.path(old).exists());
            assert!(home.path(&format!("{old}.removed/cookies.sqlite")).exists());
        }
        home.lock(&format!("{old}.removed"), 0o755);
        home.places.finish().unwrap();
        home.assert_switched();
    }

    #[test]
    fn files_that_still_go_back_are_not_forgotten_for_the_other_kind() {
        let home = Home::new();
        left_aside(&home);
        let personal =
            home.places
                .request(TeamsContext::Personal, Vec::new(), "bob@outlook.example");
        assert!(personal.is_err());
        home.places.finish().unwrap();
        assert!(
            home.places
                .kept(TeamsContext::Work)
                .is("ada@contoso.example")
        );
    }

    #[test]
    fn a_cache_that_cannot_be_read_is_not_called_another_account() {
        let break_cache = |home: &Home| {
            let database = database_in(home);
            for journal in JOURNALS {
                remove(&with_suffix(&database, journal)).unwrap();
            }
            std::fs::write(&database, "no database at all").unwrap();
        };
        let home = Home::new();
        home.request();
        break_cache(&home);
        let error = home.places.finish().unwrap_err().to_string();
        assert!(error.contains("could not check whose account"), "{error}");
        assert!(home.path("share/conflux-chrome/Default/Cookies").exists());

        let home = Home::new();
        home.request();
        let store = Store::open(&database_in(&home)).unwrap();
        store.set_meta("me_email", "cleo@contoso.example").unwrap();
        drop(store);
        let error = home.places.finish().unwrap_err().to_string();
        assert!(error.contains("is not the one you chose"), "{error}");

        // The question already said that nobody can tell: a broken cache can still be removed.
        let home = Home::new();
        break_cache(&home);
        home.request();
        home.places.finish().unwrap();
        assert!(!home.path("share/conflux-chrome").exists());
    }

    #[test]
    fn a_request_that_stays_is_announced() {
        let home = Home::new();
        home.request();
        let request = home.places.data_dir.join(REQUEST_FILE);
        std::fs::set_permissions(&request, PermissionsExt::from_mode(0o400)).unwrap();
        home.lock("share/conflux", 0o555);
        let error = home.places.finish().unwrap_err().to_string();
        home.lock("share/conflux", 0o755);
        assert!(
            error.contains("will try again at the next start"),
            "{error}"
        );
        assert_eq!(
            home.places.kept(TeamsContext::Work).names,
            ["ada@contoso.example", "alovelace@contoso.example"]
        );
        home.places.finish().unwrap();
        home.assert_switched();
    }

    #[test]
    fn only_the_account_that_was_confirmed_goes() {
        let home = Home::new();
        let store = Store::open(&home.places.database(TeamsContext::Work)).unwrap();
        home.request();
        store.set_meta("me_email", "cleo@contoso.example").unwrap();
        drop(store);
        let before = files(home.folder.path());
        assert!(home.places.finish().is_err());
        home.places.finish().unwrap();
        let left: Vec<_> = before
            .into_iter()
            .filter(|name| !name.ends_with(REQUEST_FILE))
            .collect();
        assert_eq!(files(home.folder.path()), left);
        assert!(
            home.places
                .kept(TeamsContext::Work)
                .is("cleo@contoso.example")
        );

        // Killed halfway and somebody signed in since: that account stays.
        let home = Home::new();
        home.request();
        let database = home.places.database(TeamsContext::Work);
        std::fs::rename(&database, with_suffix(&database, ASIDE)).unwrap();
        let store = Store::open(&database).unwrap();
        store.set_meta("me_email", "cleo@contoso.example").unwrap();
        drop(store);
        assert!(home.places.finish().is_err());
        assert!(
            home.places
                .kept(TeamsContext::Work)
                .is("cleo@contoso.example")
        );
        assert!(home.path("share/conflux-chrome/Default/Cookies").exists());
    }

    /// The files of a cache whose app was killed: what was written last is only in the journal.
    fn killed_cache(name: &str) -> (Vec<u8>, Vec<u8>) {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("cache.sqlite3");
        drop(Store::open(&path).unwrap());
        let store = Store::open(&path).unwrap();
        store.set_meta("me_email", name).unwrap();
        let read = |path: &Path| std::fs::read(path).unwrap();
        let journal = read(&with_suffix(&path, "-wal"));
        assert!(!journal.is_empty());
        (read(&path), journal)
    }

    #[test]
    fn a_newer_caches_journal_does_not_get_into_the_old_cache() {
        let home = Home::new();
        home.request();
        let database = home.places.database(TeamsContext::Work);
        for path in home.places.account_paths(TeamsContext::Work, "").unwrap() {
            if path.starts_with(&home.places.data_dir) {
                std::fs::rename(&path, with_suffix(&path, ASIDE)).unwrap();
            }
        }
        let (_, journal) = killed_cache("cleo@contoso.example");
        std::fs::write(with_suffix(&database, "-wal"), journal).unwrap();
        home.lock("flatpak/data", 0o555);
        let result = home.places.finish();
        home.lock("flatpak/data", 0o755);
        assert!(result.is_err());
        // Its own journal is back with it.
        let store = Store::open(&database).unwrap();
        assert_eq!(
            store.meta("me_email").unwrap().as_deref(),
            Some("ada@contoso.example")
        );
        assert_eq!(store.meta("call_mic").unwrap().as_deref(), Some("usb"));
        drop(store);

        // It had none when it was moved.
        let home = Home::new();
        for path in home.places.account_paths(TeamsContext::Work, "").unwrap() {
            if path.starts_with(&home.places.data_dir) {
                remove(&path).unwrap();
            }
        }
        std::fs::write(with_suffix(&database_in(&home), ASIDE), "old").unwrap();
        for journal in JOURNALS {
            std::fs::write(with_suffix(&database_in(&home), journal), "newer").unwrap();
        }
        home.places.put_back(TeamsContext::Work);
        assert_eq!(std::fs::read(database_in(&home)).unwrap(), b"old");
        for journal in JOURNALS {
            assert!(!with_suffix(&database_in(&home), journal).exists());
        }
    }

    fn database_in(home: &Home) -> PathBuf {
        home.places.database(TeamsContext::Work)
    }

    #[test]
    fn the_old_caches_own_journal_comes_back_with_it() {
        let (cache, journal) = killed_cache("ada@contoso.example");
        // Killed before anything of the cache moved, or after its journal did.
        for journal_moved in [false, true] {
            let home = Home::new();
            home.request();
            let database = home.places.database(TeamsContext::Work);
            std::fs::write(&database, &cache).unwrap();
            let wal = with_suffix(&database, "-wal");
            std::fs::write(&wal, &journal).unwrap();
            if journal_moved {
                std::fs::rename(&wal, with_suffix(&wal, ASIDE)).unwrap();
            } else {
                let path = home.places.data_dir.join(REQUEST_FILE);
                let mut request = Request::load(&path).unwrap().unwrap();
                request.names = vec!["ada@contoso.example".to_owned()];
                request.save(&path).unwrap();
            }
            home.lock("flatpak/data", 0o555);
            assert!(home.places.finish().is_err());
            home.lock("flatpak/data", 0o755);
            assert_eq!(
                home.places.kept(TeamsContext::Work).names,
                ["ada@contoso.example"],
                "{journal_moved}"
            );
        }
    }

    #[test]
    fn a_databases_journals_move_first() {
        let home = Home::new();
        for journal in JOURNALS {
            home.write(&format!("share/conflux/cache.sqlite3{journal}"));
        }
        let paths = home.places.account_paths(TeamsContext::Work, "").unwrap();
        let at = |name: &str| paths.iter().position(|path| path.ends_with(name)).unwrap();
        for journal in JOURNALS {
            assert!(at(&format!("cache.sqlite3{journal}")) < at("cache.sqlite3"));
        }
    }

    #[test]
    fn call_settings_are_carried_over_once() {
        let home = Home::new();
        home.request();
        // Something stays, so the request does too.
        home.lock("share/conflux-chrome/Default", 0o555);
        home.places.finish().unwrap();
        let store = Store::open(&home.places.database(TeamsContext::Work)).unwrap();
        assert_eq!(store.meta("call_mic").unwrap().as_deref(), Some("usb"));
        store.set_meta("call_mic", "headset").unwrap();
        drop(store);
        home.lock("share/conflux-chrome.removed/Default", 0o755);
        home.places.finish().unwrap();
        let store = Store::open(&home.places.database(TeamsContext::Work)).unwrap();
        assert_eq!(store.meta("call_mic").unwrap().as_deref(), Some("headset"));
    }

    #[test]
    fn the_request_is_for_the_user_only_and_leaves_no_staged_file() {
        let home = Home::new();
        let request = home.places.data_dir.join(REQUEST_FILE);
        // A link with the staged file's name is not written through.
        home.write("elsewhere/mine");
        symlink(home.path("elsewhere/mine"), staged(&request)).unwrap();
        home.request();
        assert_eq!(
            std::fs::read(home.path("elsewhere/mine")).unwrap(),
            b"x",
            "written through the link"
        );
        let mode = std::fs::metadata(&request).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        // Killed while writing one.
        std::fs::remove_file(&request).unwrap();
        std::fs::write(staged(&request), "{").unwrap();
        home.places.finish().unwrap();
        assert!(!staged(&request).exists());
    }

    #[test]
    fn notifications_of_every_cache_are_named() {
        let chat = |id: &str| store::ChatRecord {
            id: id.to_owned(),
            ..store::ChatRecord::default()
        };
        let home = Home::new();
        let guest = home.path(&format!("share/conflux/cache-{TENANT}.sqlite3"));
        for (path, id) in [
            (home.places.database(TeamsContext::Work), "home-chat"),
            (guest, "guest-chat"),
            (home.places.database(TeamsContext::Personal), "personal"),
        ] {
            Store::open(&path)
                .unwrap()
                .upsert_chats(&[chat(id)])
                .unwrap();
        }
        let work = home.places.notification_ids(TeamsContext::Work);
        for id in [
            "conversation-home-chat",
            "conversation-guest-chat",
            "ring-1",
        ] {
            assert!(work.iter().any(|named| named == id), "{id}");
        }
        assert_eq!(
            home.places.notification_ids(TeamsContext::Personal),
            ["conversation-personal", "mention-personal"]
        );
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
        let bob = vec!["bob@contoso.example".to_owned()];
        let again = home
            .places
            .request(TeamsContext::Work, bob, "cleo@contoso.example");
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
