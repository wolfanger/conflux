//! The unread count on the app's icon in docks, as Rusty Teams'
//! `crates/app-base/src/notify/platform/linux_badge.rs`: the Unity LauncherEntry API, an `Update`
//! signal on the session bus that GNOME's Dash to Dock and Ubuntu Dock (and Plank, KDE's task
//! manager) show. Docks keep the entry while this process is on the bus.

use std::cell::Cell;
use std::rc::Rc;

use gtk::gio;
use gtk::glib;
use gtk::prelude::*;

const OBJECT_PATH: &str = "/com/canonical/Unity/LauncherEntry";
const INTERFACE: &str = "com.canonical.Unity.LauncherEntry";
/// The name a Unity-compatible dock owns; when it (re)starts it needs the count again.
const DOCK_NAME: &str = "com.canonical.Unity";

pub struct LauncherBadge {
    connection: Option<gio::DBusConnection>,
    count: Rc<Cell<usize>>,
}

impl LauncherBadge {
    /// Without a session bus there is nothing to show it on; the badge then does nothing.
    pub fn start() -> LauncherBadge {
        let connection = gio::bus_get_sync(gio::BusType::Session, None::<&gio::Cancellable>)
            .inspect_err(|error| log::debug!("launcher badge unavailable: {error}"))
            .ok();
        LauncherBadge::on(connection)
    }

    fn on(connection: Option<gio::DBusConnection>) -> LauncherBadge {
        let count = Rc::new(Cell::new(0));
        if let Some(connection) = &connection {
            // The dock can start after us or restart without the count changing.
            let count = count.clone();
            gio::bus_watch_name_on_connection(
                connection,
                DOCK_NAME,
                gio::BusNameWatcherFlags::NONE,
                move |connection, _, _| emit(&connection, count.get()),
                |_, _| {},
            );
        }
        LauncherBadge { connection, count }
    }

    /// The full count, also above 9: docks draw it themselves.
    pub fn set_count(&self, count: usize) {
        if self.count.replace(count) == count {
            return;
        }
        if let Some(connection) = &self.connection {
            emit(connection, count);
        }
    }
}

fn emit(connection: &gio::DBusConnection, count: usize) {
    if let Err(error) = connection.emit_signal(
        None,
        OBJECT_PATH,
        INTERFACE,
        "Update",
        Some(&update(&launcher_uri(), count)),
    ) {
        log::debug!("launcher badge not updated: {error}");
    }
}

/// The desktop file the dock knows the app by. Every `--account` shares it, as the app id.
fn launcher_uri() -> String {
    format!("application://{}.desktop", crate::APP_ID)
}

/// `(sa{sv})`: the app and its `count`, shown while it is not zero.
fn update(uri: &str, count: usize) -> glib::Variant {
    let properties = glib::VariantDict::new(None);
    properties.insert_value("count", &(count as i64).to_variant());
    properties.insert_value("count-visible", &(count != 0).to_variant());
    glib::Variant::tuple_from_iter([uri.to_variant(), properties.end()])
}

/// What the dock counts, Rusty Teams' `taskbar_badge_count`: the Activity feed's new items and
/// the chats with new messages, muted ones left out. Channels with an @mention count there only
/// in its adaptive rail, which Conflux does not have.
pub fn count(new_activity: u32, unread_chats: usize) -> usize {
    new_activity as usize + unread_chats
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_dock_hears_the_app_and_its_count() {
        assert_eq!(
            launcher_uri(),
            "application://io.github.wolfanger.Conflux.desktop"
        );
        let shown = update(&launcher_uri(), 12);
        assert_eq!(shown.type_().as_str(), "(sa{sv})");
        assert_eq!(
            shown.child_value(0).str(),
            Some("application://io.github.wolfanger.Conflux.desktop")
        );
        let properties = glib::VariantDict::new(Some(&shown.child_value(1)));
        assert_eq!(properties.lookup::<i64>("count").unwrap(), Some(12));
        assert_eq!(
            properties.lookup::<bool>("count-visible").unwrap(),
            Some(true)
        );
        let cleared = glib::VariantDict::new(Some(&update(&launcher_uri(), 0).child_value(1)));
        assert_eq!(cleared.lookup::<i64>("count").unwrap(), Some(0));
        assert_eq!(
            cleared.lookup::<bool>("count-visible").unwrap(),
            Some(false)
        );
    }

    /// On a bus of its own, as a dock hears it: each new count once, and the count again when a
    /// dock (re)starts.
    #[test]
    fn docks_hear_the_count_on_the_session_bus() {
        let Some(daemon) = glib::find_program_in_path("dbus-daemon") else {
            eprintln!("no dbus-daemon: skipped");
            return;
        };
        let mut bus = std::process::Command::new(daemon)
            .args(["--session", "--nofork", "--print-address"])
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("dbus-daemon starts");
        let mut address = String::new();
        std::io::BufRead::read_line(
            &mut std::io::BufReader::new(bus.stdout.take().unwrap()),
            &mut address,
        )
        .unwrap();
        let connect = || {
            gio::DBusConnection::for_address_sync(
                address.trim(),
                gio::DBusConnectionFlags::AUTHENTICATION_CLIENT
                    | gio::DBusConnectionFlags::MESSAGE_BUS_CONNECTION,
                None,
                None::<&gio::Cancellable>,
            )
            .unwrap()
        };
        let context = glib::MainContext::new();
        let heard = context
            .with_thread_default(|| {
                let dock = connect();
                let heard = Rc::new(std::cell::RefCell::new(Vec::new()));
                let _subscription = {
                    let heard = heard.clone();
                    dock.subscribe_to_signal(
                        None,
                        Some(INTERFACE),
                        Some("Update"),
                        Some(OBJECT_PATH),
                        None,
                        gio::DBusSignalFlags::NONE,
                        move |signal| {
                            let properties =
                                glib::VariantDict::new(Some(&signal.parameters.child_value(1)));
                            heard.borrow_mut().push((
                                signal.parameters.child_value(0).str().unwrap().to_owned(),
                                properties.lookup::<i64>("count").unwrap().unwrap(),
                                properties.lookup::<bool>("count-visible").unwrap().unwrap(),
                            ));
                        },
                    )
                };
                let wait_for = |count: usize| {
                    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
                    while heard.borrow().len() < count && std::time::Instant::now() < deadline {
                        context.iteration(false);
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                };
                let badge = LauncherBadge::on(Some(connect()));
                badge.set_count(3);
                wait_for(1);
                badge.set_count(3);
                badge.set_count(0);
                wait_for(2);
                badge.set_count(12);
                wait_for(3);
                // A dock comes up: it hears the count without a change.
                let _owner = gio::bus_own_name_on_connection(
                    &dock,
                    DOCK_NAME,
                    gio::BusNameOwnerFlags::NONE,
                    |_, _| {},
                    |_, _| {},
                );
                wait_for(4);
                heard.borrow().clone()
            })
            .unwrap();
        let _ = bus.kill();
        let _ = bus.wait();
        let uri = launcher_uri();
        assert_eq!(
            heard,
            [
                (uri.clone(), 3, true),
                (uri.clone(), 0, false),
                (uri.clone(), 12, true),
                (uri, 12, true),
            ]
        );
    }

    #[test]
    fn activity_and_unread_chats_add_up() {
        assert_eq!(count(0, 0), 0);
        assert_eq!(count(2, 3), 5);
    }
}
