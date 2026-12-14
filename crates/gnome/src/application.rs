//! `AdwApplication` setup: single instance, actions and shortcuts, preferences, about.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};

use crate::backend::{self, Backend, Command};
use crate::settings::{self, Settings};
use crate::ui::window::Window;
use crate::{APP_ID, APP_NAME, Arguments};

struct State {
    arguments: Arguments,
    window: RefCell<Option<Rc<Window>>>,
    backend: RefCell<Option<Backend>>,
    settings: Rc<RefCell<Settings>>,
    first_activation: Cell<bool>,
}

pub fn run(arguments: Arguments) -> glib::ExitCode {
    // Demo runs never take over (or hand off to) a running real instance.
    let flags = if arguments.demo {
        gio::ApplicationFlags::NON_UNIQUE
    } else {
        gio::ApplicationFlags::empty()
    };
    let app = adw::Application::builder()
        .application_id(APP_ID)
        .flags(flags)
        .build();
    let state = Rc::new(State {
        arguments,
        window: RefCell::default(),
        backend: RefCell::default(),
        settings: Rc::new(RefCell::new(Settings::load())),
        first_activation: Cell::new(true),
    });

    {
        let state = state.clone();
        app.connect_startup(move |app| {
            glib::set_application_name(APP_NAME);
            gtk::Window::set_default_icon_name(APP_ID);
            crate::ui::load_css();
            add_actions(app, &state);
        });
    }
    {
        let state = state.clone();
        app.connect_activate(move |app| activate(app, &state));
    }
    {
        let state = state.clone();
        app.connect_shutdown(move |_| {
            if let Some(backend) = state.backend.borrow().as_ref() {
                backend.shutdown();
            }
        });
    }
    // Options were parsed by clap already; GApplication only gets the program name.
    let program = std::env::args().next().unwrap_or_default();
    app.run_with_args(&[program])
}

fn menu() -> gio::Menu {
    let menu = gio::Menu::new();
    let main = gio::Menu::new();
    main.append(Some("_Preferences"), Some("app.preferences"));
    main.append(Some(&format!("_About {APP_NAME}")), Some("app.about"));
    menu.append_section(None, &main);
    let quit = gio::Menu::new();
    quit.append(Some("_Quit"), Some("app.quit"));
    menu.append_section(None, &quit);
    menu
}

fn activate(app: &adw::Application, state: &Rc<State>) {
    let first = state.first_activation.replace(false);
    if let Some(window) = state.window.borrow().as_ref() {
        window.window.present();
        return;
    }
    let started = if state.arguments.demo {
        backend::demo::start()
    } else {
        backend::live::start()
    };
    let (backend, events) = match started {
        Ok(started) => started,
        Err(error) => {
            log::error!("could not start: {error}");
            fatal(app, &error.to_string());
            return;
        }
    };
    *state.backend.borrow_mut() = Some(backend.clone());
    let window = Window::new(
        app,
        backend,
        events,
        state.settings.clone(),
        &menu().upcast(),
    );
    if !(first && state.arguments.background) {
        window.window.present();
    }
    *state.window.borrow_mut() = Some(window);
}

/// Without a cache there is nothing to show: explain and let the user quit.
fn fatal(app: &adw::Application, detail: &str) {
    let page = adw::StatusPage::builder()
        .icon_name("dialog-error-symbolic")
        .title("Could Not Start")
        .description(format!(
            "The message cache could not be opened.\n\n{detail}"
        ))
        .build();
    let view = adw::ToolbarView::new();
    view.add_top_bar(&adw::HeaderBar::new());
    view.set_content(Some(&page));
    adw::ApplicationWindow::builder()
        .application(app)
        .title(APP_NAME)
        .default_width(480)
        .default_height(360)
        .content(&view)
        .build()
        .present();
}

fn add_actions(app: &adw::Application, state: &Rc<State>) {
    let quit = gio::ActionEntry::builder("quit")
        .activate(|app: &adw::Application, _, _| {
            for window in app.windows() {
                window.set_visible(false);
            }
            app.quit();
        })
        .build();
    let about = {
        let state = state.clone();
        gio::ActionEntry::builder("about")
            .activate(move |_: &adw::Application, _, _| show_about(&state))
            .build()
    };
    let preferences = {
        let state = state.clone();
        gio::ActionEntry::builder("preferences")
            .activate(move |_: &adw::Application, _, _| show_preferences(&state))
            .build()
    };
    let open = {
        let state = state.clone();
        gio::ActionEntry::builder("open-conversation")
            .parameter_type(Some(glib::VariantTy::STRING))
            .activate(move |_: &adw::Application, _, parameter| {
                let Some(id) = parameter.and_then(|value| value.get::<String>()) else {
                    return;
                };
                if let Some(window) = state.window.borrow().as_ref() {
                    window.window.present();
                    window.open_id(&id);
                }
            })
            .build()
    };
    app.add_action_entries([quit, about, preferences, open]);
    app.set_accels_for_action("app.quit", &["<Control>q"]);
    app.set_accels_for_action("app.preferences", &["<Control>comma"]);
    app.set_accels_for_action("window.close", &["<Control>w"]);
}

fn parent(state: &State) -> Option<gtk::Widget> {
    state
        .window
        .borrow()
        .as_ref()
        .map(|window| window.window.clone().upcast())
}

fn show_about(state: &State) {
    let about = adw::AboutDialog::builder()
        .application_name(APP_NAME)
        .application_icon(APP_ID)
        .version(env!("CARGO_PKG_VERSION"))
        .developer_name("Rusty Teams contributors")
        .comments("Unofficial Microsoft Teams client for GNOME. Not affiliated with Microsoft.")
        .website("https://github.com/danieldaeschle/rusty-teams")
        .license_type(gtk::License::MitX11)
        .build();
    about.add_credit_section(
        Some("Based on"),
        &["Rusty Teams by Daniel Däschle https://github.com/danieldaeschle/rusty-teams"],
    );
    about.present(parent(state).as_ref());
}

fn switch_row(title: &str, subtitle: &str, active: bool) -> adw::SwitchRow {
    adw::SwitchRow::builder()
        .title(title)
        .subtitle(subtitle)
        .active(active)
        .build()
}

fn show_preferences(state: &Rc<State>) {
    let current = state.settings.borrow().clone();
    let background = switch_row(
        "Run in Background",
        "Keep receiving messages and notifications after the window is closed",
        current.run_in_background,
    );
    let autostart = switch_row(
        "Start on Login",
        "Start in the background when you log in",
        current.autostart,
    );
    let notifications = switch_row(
        "Desktop Notifications",
        "New chat messages and @mentions in channels",
        current.notifications,
    );
    let general = adw::PreferencesGroup::builder().title("Behavior").build();
    general.add(&background);
    general.add(&autostart);
    let alerts = adw::PreferencesGroup::builder()
        .title("Notifications")
        .build();
    alerts.add(&notifications);
    let page = adw::PreferencesPage::new();
    page.add(&general);
    page.add(&alerts);

    let demo = state
        .backend
        .borrow()
        .as_ref()
        .is_some_and(|backend| backend.demo);
    if !demo {
        let sign_in = adw::ButtonRow::builder()
            .title("Show Sign-In Window")
            .build();
        let weak = Rc::downgrade(state);
        sign_in.connect_activated(move |_| {
            if let Some(state) = weak.upgrade()
                && let Some(backend) = state.backend.borrow().as_ref()
            {
                backend.send(Command::ShowSignIn);
            }
        });
        let account = adw::PreferencesGroup::builder()
            .title("Account")
            .description("Teams runs in a separate browser profile in the background. Its window opens when Microsoft asks you to sign in.")
            .build();
        account.add(&sign_in);
        page.add(&account);
    }

    let dialog = adw::PreferencesDialog::builder()
        .title("Preferences")
        .build();
    dialog.add(&page);

    let save = {
        let state = state.clone();
        let (background, autostart, notifications) =
            (background.clone(), autostart.clone(), notifications.clone());
        move || {
            let new = Settings {
                run_in_background: background.is_active(),
                autostart: autostart.is_active(),
                notifications: notifications.is_active(),
            };
            let old = state.settings.replace(new.clone());
            if old.autostart != new.autostart {
                settings::apply_autostart(new.autostart);
            }
            new.save();
            if let Some(window) = state.window.borrow().as_ref() {
                window.apply_settings();
            }
        }
    };
    let save = Rc::new(save);
    for row in [&background, &autostart, &notifications] {
        let save = save.clone();
        row.connect_active_notify(move |_| save());
    }
    dialog.present(parent(state).as_ref());
}
