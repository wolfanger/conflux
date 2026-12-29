//! The tray icon, as Rusty Teams' on Linux (`crates/app-base/src/notify/platform/linux_tray.rs`;
//! what its items do is `poll_tray` in `crates/app/src/notify/center.rs`): a StatusNotifierItem on
//! the session bus through `ksni`. GNOME shows it with the AppIndicator extension, KDE Plasma by
//! itself. Rusty Teams' `tray-icon` crate draws its menu with GTK 3 on Linux, which cannot load
//! into this GTK 4 process.
//!
//! The item runs on the tokio runtime; what is picked in it comes back to the GTK main loop over a
//! channel. Without a StatusNotifierWatcher nothing shows and the app behaves as without a tray;
//! the item registers when a watcher appears, and again after one restarts.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use chatsvc::{ForcedKind, PresenceStatus};
use chrono::{DateTime, TimeZone};
use gtk::glib::{self, prelude::ToVariant as _};
use ksni::menu::{CheckmarkItem, StandardItem, SubMenu};
use ksni::{Category, MenuItem, ToolTip, TrayMethods as _};

use crate::format::Clock;
use crate::i18n::{gettext, tr};
use crate::status::{self, CHOICES, StatusDuration, choice_label, presence_text};

/// A tray host shows the icon: a StatusNotifierWatcher took the item.
static AVAILABLE: AtomicBool = AtomicBool::new(false);

pub fn available() -> bool {
    AVAILABLE.load(Ordering::Relaxed)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    /// The icon itself (a double click in GNOME): hides the main window when it is in front,
    /// else shows it.
    Toggle,
    Open,
    SetStatus(ForcedKind),
    SetStatusDuration(StatusDuration),
    ResetStatus,
    /// Preferences: its first page has the notifications.
    Notifications,
    Quit,
}

/// What the tray shows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct State {
    /// The status submenu's title: your status as the status button says it.
    pub title: String,
    /// The status you set, checked in the submenu.
    pub forced: Option<ForcedKind>,
    /// Chats with new messages, muted ones left out.
    pub unread: usize,
    /// A personal account sets no status here: the menu has no status submenu.
    pub without_status: bool,
}

impl State {
    pub fn new<Zone: TimeZone>(
        status: &PresenceStatus,
        unread: usize,
        now: &DateTime<Zone>,
        clock: Clock,
    ) -> State
    where
        Zone::Offset: std::fmt::Display,
    {
        let summary = status::summary(status, now, clock);
        let title = match summary.until {
            Some(until) => tr!("{status} · {until}", status = summary.label, until = until),
            None => summary.label,
        };
        State {
            title,
            forced: status.forced.map(|forced| forced.kind),
            unread,
            without_status: false,
        }
    }
}

/// The app's symbolic icon, with a dot while chats have new messages (Rusty Teams'
/// `tray-unread-symbolic`).
pub fn icon_name(unread: usize) -> String {
    if unread > 0 {
        format!("{}-unread-symbolic", crate::APP_ID)
    } else {
        format!("{}-symbolic", crate::APP_ID)
    }
}

/// The status menu's action (`ui/status.rs`) that does what a status item of the tray picks.
pub fn status_action(command: Command) -> Option<(&'static str, Option<glib::Variant>)> {
    match command {
        Command::SetStatus(kind) => Some(("status.set", Some(kind.code().to_variant()))),
        Command::SetStatusDuration(duration) => {
            let index = StatusDuration::ALL
                .iter()
                .position(|each| *each == duration)?;
            Some(("status.duration", Some((index as u32).to_variant())))
        }
        Command::ResetStatus => Some(("status.reset", None)),
        _ => None,
    }
}

/// A pick, with the host's activation token that lets a window come to the front on Wayland.
type Pick = (Command, Option<String>);

struct Item {
    id: String,
    theme_path: String,
    state: Arc<Mutex<State>>,
    picks: async_channel::Sender<Pick>,
}

impl Item {
    fn send(&self, command: Command) {
        let _ = self
            .picks
            .try_send((command, ksni::current_xdg_activation_token()));
    }

    fn state(&self) -> State {
        self.state
            .lock()
            .map(|state| state.clone())
            .unwrap_or_default()
    }
}

fn entry(label: &str, command: Command) -> MenuItem<Item> {
    StandardItem {
        label: label.to_owned(),
        activate: Box::new(move |item: &mut Item| item.send(command)),
        ..Default::default()
    }
    .into()
}

/// Rusty Teams' menu, in GNOME's capitalization.
fn menu(state: &State) -> Vec<MenuItem<Item>> {
    let mut entries = vec![entry(&gettext("Open"), Command::Open), MenuItem::Separator];
    if !state.without_status {
        entries.push(status_menu(state));
    }
    entries.extend([
        entry(&gettext("Notifications"), Command::Notifications),
        MenuItem::Separator,
        entry(&gettext("Quit"), Command::Quit),
    ]);
    entries
}

/// Titled with your status: the choices with the one you set checked, Duration (for a status
/// other than Available) and Reset Status.
fn status_menu(state: &State) -> MenuItem<Item> {
    let mut entries: Vec<MenuItem<Item>> = CHOICES
        .into_iter()
        .map(|kind| {
            CheckmarkItem {
                label: presence_text(choice_label(kind)),
                checked: state.forced == Some(kind),
                activate: Box::new(move |item: &mut Item| item.send(Command::SetStatus(kind))),
                ..Default::default()
            }
            .into()
        })
        .collect();
    entries.push(MenuItem::Separator);
    let lasting = state
        .forced
        .is_some_and(|kind| kind != ForcedKind::Available);
    let durations = StatusDuration::ALL
        .into_iter()
        .map(|duration| {
            StandardItem {
                label: gettext(duration.label()),
                enabled: lasting,
                activate: Box::new(move |item: &mut Item| {
                    item.send(Command::SetStatusDuration(duration))
                }),
                ..Default::default()
            }
            .into()
        })
        .collect();
    entries.push(
        SubMenu {
            label: gettext("Duration"),
            enabled: lasting,
            submenu: durations,
            ..Default::default()
        }
        .into(),
    );
    entries.push(entry(&gettext("Reset Status"), Command::ResetStatus));
    SubMenu {
        label: state.title.clone(),
        submenu: entries,
        ..Default::default()
    }
    .into()
}

impl ksni::Tray for Item {
    fn id(&self) -> String {
        self.id.clone()
    }

    fn title(&self) -> String {
        crate::APP_NAME.to_owned()
    }

    fn category(&self) -> Category {
        Category::Communications
    }

    fn icon_name(&self) -> String {
        icon_name(self.state().unread)
    }

    fn icon_theme_path(&self) -> String {
        self.theme_path.clone()
    }

    fn tool_tip(&self) -> ToolTip {
        ToolTip {
            title: crate::APP_NAME.to_owned(),
            ..Default::default()
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        self.send(Command::Toggle);
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        menu(&self.state())
    }

    fn watcher_online(&self) {
        AVAILABLE.store(true, Ordering::Relaxed);
    }

    fn watcher_offline(&self, reason: ksni::OfflineReason) -> bool {
        log::info!("no tray icon until a StatusNotifierWatcher appears: {reason:?}");
        AVAILABLE.store(false, Ordering::Relaxed);
        // The item stays and registers with the next watcher.
        true
    }
}

/// Rusty Teams names the item after the desktop entry, per account.
fn item_id() -> String {
    let account = crate::paths::scope()
        .strip_prefix(crate::PROJECT)
        .unwrap_or_default();
    format!("{}{account}", crate::APP_ID)
}

/// Running from the source tree, the host finds both icons there (as loose files, which a
/// GTK-style icon theme reads from any folder); an installed app's are in the icon theme.
fn theme_path() -> String {
    let folder = format!("{}/hicolor/symbolic/apps", crate::ui::SOURCE_ICONS);
    if std::path::Path::new(&folder).is_dir() {
        folder
    } else {
        String::new()
    }
}

/// The tray item, seen from the GTK main loop.
pub struct Tray {
    state: Arc<Mutex<State>>,
    handle: RefCell<Option<ksni::Handle<Item>>>,
}

impl Tray {
    /// Puts the item on the session bus; picks arrive at `on_pick` on the GTK main loop.
    pub fn start(state: State, on_pick: impl Fn(Command, Option<String>) + 'static) -> Rc<Tray> {
        let (picks, received) = async_channel::unbounded();
        let tray = Rc::new(Tray {
            state: Arc::new(Mutex::new(state)),
            handle: RefCell::default(),
        });
        let item = Item {
            id: item_id(),
            theme_path: theme_path(),
            state: tray.state.clone(),
            picks,
        };
        // Until the item reports that no watcher took it.
        AVAILABLE.store(true, Ordering::Relaxed);
        let weak = Rc::downgrade(&tray);
        glib::spawn_future_local(async move {
            // Without a watcher the item waits for one instead of failing.
            let spawned = crate::runtime::run(item.assume_sni_available(true).spawn()).await;
            match (spawned, weak.upgrade()) {
                (Some(Ok(handle)), Some(tray)) => {
                    *tray.handle.borrow_mut() = Some(handle);
                    tray.refresh();
                }
                (Some(Ok(handle)), None) => drop(handle.shutdown()),
                (Some(Err(error)), _) => {
                    AVAILABLE.store(false, Ordering::Relaxed);
                    log::info!("no tray icon: {error}");
                }
                (None, _) => AVAILABLE.store(false, Ordering::Relaxed),
            }
        });
        glib::spawn_future_local(async move {
            while let Ok((command, token)) = received.recv().await {
                on_pick(command, token);
            }
        });
        tray
    }

    pub fn sync(&self, state: State) {
        {
            let Ok(mut current) = self.state.lock() else {
                return;
            };
            if *current == state {
                return;
            }
            *current = state;
        }
        self.refresh();
    }

    /// The item reads the state again and tells the host what changed.
    fn refresh(&self) {
        if let Some(handle) = self.handle.borrow().clone() {
            crate::runtime::spawn(async move {
                handle.update(|_| ()).await;
            });
        }
    }

    pub fn shutdown(&self) {
        AVAILABLE.store(false, Ordering::Relaxed);
        // The request goes out at once; nothing needs to wait for the item to leave the bus.
        if let Some(handle) = self.handle.take() {
            drop(handle.shutdown());
        }
    }
}

#[cfg(test)]
mod tests {
    use chatsvc::ForcedAvailability;
    use chrono::{FixedOffset, Utc};

    use super::*;

    fn item() -> (Item, async_channel::Receiver<Pick>) {
        let (picks, received) = async_channel::unbounded();
        let item = Item {
            id: String::new(),
            theme_path: String::new(),
            state: Arc::default(),
            picks,
        };
        (item, received)
    }

    fn label(entry: &MenuItem<Item>) -> &str {
        match entry {
            MenuItem::Standard(item) => &item.label,
            MenuItem::Checkmark(item) => &item.label,
            MenuItem::SubMenu(item) => &item.label,
            _ => "-",
        }
    }

    fn status_entries(state: &State) -> Vec<MenuItem<Item>> {
        let MenuItem::SubMenu(status) = status_menu(state) else {
            panic!("the status is a submenu");
        };
        status.submenu
    }

    fn pick(entry: &MenuItem<Item>) -> Command {
        let (mut item, received) = item();
        match entry {
            MenuItem::Standard(entry) => (entry.activate)(&mut item),
            MenuItem::Checkmark(entry) => (entry.activate)(&mut item),
            _ => panic!("not an item"),
        }
        received.try_recv().expect("a pick").0
    }

    #[test]
    fn the_menu_is_rusty_teams_in_gnome_capitalization() {
        let state = State {
            title: "Available".to_owned(),
            ..State::default()
        };
        let entries = menu(&state);
        let labels: Vec<&str> = entries.iter().map(label).collect();
        assert_eq!(
            labels,
            ["Open", "-", "Available", "Notifications", "-", "Quit"]
        );
        assert_eq!(pick(&entries[0]), Command::Open);
        assert_eq!(pick(&entries[3]), Command::Notifications);
        assert_eq!(pick(&entries[5]), Command::Quit);
        let status = status_entries(&state);
        assert_eq!(
            status.iter().map(label).collect::<Vec<_>>(),
            [
                "Available",
                "Busy",
                "Do not disturb",
                "Be right back",
                "Appear away",
                "Appear offline",
                "-",
                "Duration",
                "Reset Status",
            ]
        );
    }

    #[test]
    fn a_personal_account_has_no_status_in_the_menu() {
        let state = State {
            title: "Available".to_owned(),
            without_status: true,
            ..State::default()
        };
        let entries = menu(&state);
        let labels: Vec<&str> = entries.iter().map(label).collect();
        assert_eq!(labels, ["Open", "-", "Notifications", "-", "Quit"]);
    }

    #[test]
    fn the_status_you_set_is_checked_and_can_last() {
        let busy = State {
            forced: Some(ForcedKind::Busy),
            ..State::default()
        };
        let entries = status_entries(&busy);
        let checked: Vec<&str> = entries
            .iter()
            .filter_map(|entry| match entry {
                MenuItem::Checkmark(item) if item.checked => Some(item.label.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(checked, ["Busy"]);
        assert_eq!(
            pick(&entries[2]),
            Command::SetStatus(ForcedKind::DoNotDisturb)
        );
        let MenuItem::SubMenu(duration) = &entries[7] else {
            panic!("Duration is a submenu");
        };
        assert!(duration.enabled);
        assert_eq!(
            pick(&duration.submenu[1]),
            Command::SetStatusDuration(StatusDuration::OneHour)
        );
        // Reset Status is always there, as in Rusty Teams.
        assert_eq!(pick(&entries[8]), Command::ResetStatus);

        // Available and no status set have nothing to last.
        for forced in [None, Some(ForcedKind::Available)] {
            let entries = status_entries(&State {
                forced,
                ..State::default()
            });
            let MenuItem::SubMenu(duration) = &entries[7] else {
                panic!("Duration is a submenu");
            };
            assert!(!duration.enabled);
            assert!(duration.submenu.iter().all(|entry| match entry {
                MenuItem::Standard(item) => !item.enabled,
                _ => false,
            }));
        }
    }

    #[test]
    fn the_title_is_your_status_with_how_long_it_lasts() {
        let now = DateTime::parse_from_rfc3339("2026-12-16T10:00:00+01:00").unwrap();
        let until = DateTime::parse_from_rfc3339("2026-12-16T17:30:00+01:00")
            .unwrap()
            .with_timezone(&Utc);
        let status = PresenceStatus {
            availability: "Busy".to_owned(),
            forced: Some(ForcedAvailability {
                kind: ForcedKind::Busy,
                expires_at: Some(until),
            }),
            ..PresenceStatus::default()
        };
        let state = State::new(&status, 2, &now, Clock::Hours24);
        assert_eq!(
            state,
            State {
                title: "Busy · until 17:30".to_owned(),
                forced: Some(ForcedKind::Busy),
                unread: 2,
                without_status: false,
            }
        );
        let unknown = State::new(
            &PresenceStatus::default(),
            0,
            &now.with_timezone(&FixedOffset::east_opt(0).unwrap()),
            Clock::Hours24,
        );
        assert_eq!(
            (unknown.title.as_str(), unknown.forced),
            ("Set status", None)
        );
    }

    #[test]
    fn new_messages_put_a_dot_on_the_icon() {
        assert_eq!(icon_name(0), "io.github.wolfanger.Conflux-symbolic");
        assert_eq!(icon_name(3), "io.github.wolfanger.Conflux-unread-symbolic");
        // Both are in the folder the host searches when running from the source tree.
        for unread in [0, 1] {
            let file = format!(
                "{}/hicolor/symbolic/apps/{}.svg",
                crate::ui::SOURCE_ICONS,
                icon_name(unread)
            );
            assert!(std::path::Path::new(&file).is_file(), "{file}");
        }
        assert!(theme_path().ends_with("/data/icons/hicolor/symbolic/apps"));
    }

    #[test]
    fn status_items_go_through_the_status_menus_actions() {
        let (action, target) = status_action(Command::SetStatus(ForcedKind::DoNotDisturb)).unwrap();
        assert_eq!(action, "status.set");
        assert_eq!(target.unwrap().str(), Some(ForcedKind::DoNotDisturb.code()));
        let (action, target) =
            status_action(Command::SetStatusDuration(StatusDuration::Today)).unwrap();
        assert_eq!(action, "status.duration");
        assert_eq!(target.unwrap().get::<u32>(), Some(3));
        assert_eq!(
            status_action(Command::ResetStatus).map(|(action, target)| (action, target.is_none())),
            Some(("status.reset", true))
        );
        assert!(status_action(Command::Open).is_none());
        assert!(status_action(Command::Quit).is_none());
    }
}
