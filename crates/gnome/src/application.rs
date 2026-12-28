//! `AdwApplication` setup: single instance, actions and shortcuts, preferences, about.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use adw::prelude::*;
use calling::AcceptMode;
use gtk::{gio, glib};

use crate::account::{self, TeamsContext};
use crate::backend::{self, Backend};
use crate::badge::LauncherBadge;
use crate::format::Clock;
use crate::i18n::{gettext, tr};
use crate::orgs::{self, Orgs};
use crate::settings::Settings;
use crate::tray::{self, Tray};
use crate::ui::call::{CallUi, ZoomStep};
use crate::ui::window::Window;
use crate::{APP_ID, APP_NAME, Arguments};

struct State {
    arguments: Arguments,
    window: RefCell<Option<Rc<Window>>>,
    backend: RefCell<Option<Backend>>,
    settings: Rc<RefCell<Settings>>,
    first_activation: Cell<bool>,
    /// A switch of organization runs; another waits until it is done.
    switching: Cell<bool>,
    /// Counts switches: events of an earlier organization's backend are dropped.
    generation: Cell<u64>,
    /// The guest org the backend runs (`None`: home), which `orgs.json` may no longer name.
    open_guest: RefCell<Option<String>>,
    /// Unsent drafts per organization (`None`: home), kept across switches.
    drafts: RefCell<HashMap<Option<String>, HashMap<String, backend::Body>>>,
    /// The tray icon, from the first window on; it shows while a tray host is there.
    tray: RefCell<Option<Rc<Tray>>>,
    /// The unread count on the dock's icon.
    badge: RefCell<Option<LauncherBadge>>,
    /// The first start's question for the email, until it is answered.
    first_start: RefCell<Option<adw::ApplicationWindow>>,
    /// Work Teams refused a personal account and the personal path runs on trial: the folder
    /// keeps it only once its sign-in has worked (the first sync).
    personal_trial: Cell<bool>,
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
        switching: Cell::new(false),
        generation: Cell::new(0),
        open_guest: RefCell::default(),
        drafts: RefCell::default(),
        tray: RefCell::default(),
        badge: RefCell::default(),
        first_start: RefCell::default(),
        personal_trial: Cell::new(false),
    });

    {
        let state = state.clone();
        app.connect_startup(move |app| {
            glib::set_application_name(APP_NAME);
            gtk::Window::set_default_icon_name(APP_ID);
            crate::calls::sounds::init();
            crate::ui::load_css();
            add_actions(app, &state);
            let state = state.clone();
            Clock::connect_changed(move || {
                if let Some(window) = state.window.borrow().as_ref() {
                    window.clock_changed();
                }
                sync_tray(&state);
            });
        });
    }
    {
        let state = state.clone();
        app.connect_activate(move |app| activate(app, &state));
    }
    {
        let state = state.clone();
        app.connect_shutdown(move |_| {
            if let Some(tray) = state.tray.borrow().as_ref() {
                tray.shutdown();
            }
            if let Some(window) = state.window.borrow().as_ref() {
                window.calls().shutdown();
            }
            if let Some(backend) = state.backend.borrow().as_ref() {
                backend.shutdown();
            }
        });
    }
    // Options were parsed by clap already; GApplication only gets the program name.
    let program = std::env::args().next().unwrap_or_default();
    app.run_with_args(&[program])
}

/// The main menu. A personal account has no calls or meetings, so nothing for them shows.
fn menu(demo: bool, context: TeamsContext) -> gio::Menu {
    let menu = gio::Menu::new();
    let list = gio::Menu::new();
    list.append(
        Some(gettext("_Mark All as Read").as_str()),
        Some("win.mark-all-read"),
    );
    menu.append_section(None, &list);
    let calls = context.capabilities().calls;
    if demo && calls {
        let scenes = gio::Menu::new();
        scenes.append(
            Some(&gettext("Simulate Incoming Call")),
            Some("app.demo-incoming-call"),
        );
        menu.append_section(Some(&gettext("Demo")), &scenes);
    }
    if calls {
        let meetings = gio::Menu::new();
        meetings.append(
            Some(gettext("_Join With a Meeting ID…").as_str()),
            Some("win.join-by-id"),
        );
        menu.append_section(None, &meetings);
    }
    let main = gio::Menu::new();
    main.append(
        Some(gettext("_Preferences").as_str()),
        Some("app.preferences"),
    );
    main.append(
        Some(gettext("_Keyboard Shortcuts").as_str()),
        Some("win.show-help-overlay"),
    );
    main.append(
        Some(&tr!("_About {app}", app = APP_NAME)),
        Some("app.about"),
    );
    menu.append_section(None, &main);
    let quit = gio::Menu::new();
    quit.append(Some(gettext("_Quit").as_str()), Some("app.quit"));
    menu.append_section(None, &quit);
    menu
}

fn activate(app: &adw::Application, state: &Rc<State>) {
    let first = state.first_activation.replace(false);
    if let Some(window) = state.window.borrow().as_ref() {
        window.window.present();
        return;
    }
    if let Some(prompt) = state.first_start.borrow().as_ref() {
        prompt.present();
        return;
    }
    // Work or personal (Rusty Teams' `AccountSession::open`): the demo by its flag, `--personal`
    // keeps personal for this account folder, a folder that ran before knows; else ask.
    let context = if state.arguments.demo {
        Some(if state.arguments.demo_personal {
            TeamsContext::Personal
        } else {
            TeamsContext::Work
        })
    } else if state.arguments.personal {
        Some(account::adopt(TeamsContext::Personal, "").context)
    } else {
        account::load_or_detect().map(|found| found.context)
    };
    match context {
        Some(context) => open_main(app, state, context, first),
        None => ask_for_email(app, state),
    }
}

/// The first start: the email tells work from personal, then the main window opens.
fn ask_for_email(app: &adw::Application, state: &Rc<State>) {
    let weak = Rc::downgrade(state);
    let prompt = crate::ui::first_start::show(app, {
        let app = app.clone();
        move |context, email| {
            let Some(state) = weak.upgrade() else {
                return;
            };
            account::adopt(context, &email);
            let prompt = state.first_start.borrow_mut().take();
            open_main(&app, &state, context, false);
            if let Some(prompt) = prompt {
                prompt.destroy();
            }
        }
    });
    // Closed unanswered: the next activation asks again.
    let weak = Rc::downgrade(state);
    prompt.connect_close_request(move |_| {
        if let Some(state) = weak.upgrade() {
            state.first_start.borrow_mut().take();
        }
        glib::Propagation::Proceed
    });
    // Shown also on a start in the background: the app cannot sign in without it.
    prompt.present();
    *state.first_start.borrow_mut() = Some(prompt);
}

fn open_main(app: &adw::Application, state: &Rc<State>, context: TeamsContext, first: bool) {
    // The demo reads and writes none of the app's folders; its orgs come as an event. A personal
    // account has no organizations.
    let orgs = if state.arguments.demo || context == TeamsContext::Personal {
        Orgs::default()
    } else {
        Orgs::load(&orgs::path())
    };
    let started = if state.arguments.demo {
        backend::demo::start(&orgs, context)
    } else {
        backend::live::start(&orgs, context)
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
    *state.open_guest.borrow_mut() = orgs.active_guest().map(|org| org.id.clone());
    let window = Window::new(
        app,
        backend,
        orgs,
        state.settings.clone(),
        &menu(state.arguments.demo, context).upcast(),
    );
    if !(first && state.arguments.background) {
        window.window.present();
    }
    // A demo leaves the desktop's tray and dock to a real instance, as Rusty Teams' demo does.
    if !state.arguments.demo && state.tray.borrow().is_none() {
        let weak = Rc::downgrade(state);
        let tray = Tray::start(window.tray_state(), {
            let app = app.clone();
            move |command, token| {
                if let Some(state) = weak.upgrade() {
                    tray_command(&app, &state, command, token);
                }
            }
        });
        *state.tray.borrow_mut() = Some(tray);
    }
    if !state.arguments.demo && state.badge.borrow().is_none() {
        *state.badge.borrow_mut() = Some(LauncherBadge::start());
    }
    *state.window.borrow_mut() = Some(window);
    sync_tray(state);
    listen(state, events, 0);
}

/// The tray follows your status and the chats with new messages; the dock's count the chats
/// with new messages and the new Activity.
fn sync_tray(state: &State) {
    let window = state.window.borrow().clone();
    let Some(window) = window else {
        return;
    };
    if let Some(tray) = state.tray.borrow().as_ref() {
        tray.sync(window.tray_state());
    }
    if let Some(badge) = state.badge.borrow().as_ref() {
        badge.set_count(window.badge_count());
    }
}

/// What is picked in the tray, as Rusty Teams' `poll_tray` (`crates/app/src/notify/center.rs`).
fn tray_command(
    app: &adw::Application,
    state: &Rc<State>,
    command: tray::Command,
    token: Option<String>,
) {
    let Some(window) = state.window.borrow().clone() else {
        return;
    };
    let present = || {
        // The host's token lets the window come to the front on Wayland.
        if let Some(token) = &token {
            window.window.set_startup_id(token);
        }
        window.window.present();
    };
    match command {
        tray::Command::Toggle => {
            if window.window.is_visible() && window.window.is_active() {
                window.window.set_visible(false);
            } else {
                present();
            }
        }
        tray::Command::Open => present(),
        tray::Command::Notifications => {
            present();
            window.show_preferences(Some("notifications"));
        }
        tray::Command::Quit => {
            // The app is not in front for a tray click, so the question shows in the main
            // window, raised (Rusty Teams' `QuitFrom::MainWindow`).
            if window.calls().in_call() {
                present();
            }
            quit(app, state, Some(window.window.clone().upcast()));
        }
        status => {
            if let Some((action, target)) = tray::status_action(status) {
                window.status_action(action, target.as_ref());
                sync_tray(state);
            }
        }
    }
}

/// Backend events go to the window of the open organization; those of an earlier one are
/// dropped, as is a list of orgs while a switch runs (it would write the old open org back).
fn listen(state: &Rc<State>, events: backend::Events, generation: u64) {
    let state = state.clone();
    glib::spawn_future_local(async move {
        while let Ok(event) = events.recv().await {
            if state.generation.get() != generation {
                return;
            }
            if state.switching.get() && matches!(event, backend::Event::Orgs(_)) {
                continue;
            }
            if let backend::Event::SwitchToPersonal = event {
                switch_to_personal(&state);
                continue;
            }
            // The personal sign-in worked: from now on the folder is personal.
            if matches!(
                event,
                backend::Event::Connection(backend::Connection::Online)
            ) && state.personal_trial.replace(false)
            {
                log::info!("personal sign-in worked: the account folder is personal now");
                account::adopt(TeamsContext::Personal, "");
            }
            let window = state.window.borrow().clone();
            if let Some(window) = window {
                let tray_changed = matches!(
                    event,
                    backend::Event::SidebarChanged
                        | backend::Event::OwnStatus(_)
                        | backend::Event::ActivityChanged
                );
                window.handle(event);
                if tray_changed {
                    sync_tray(&state);
                }
            }
        }
    });
}

/// Opens another organization of the account, as Rusty Teams' `switch_org`
/// (`crates/app-state/src/org_actions.rs`): its own cache and a new session for its tenant, in a
/// new window that replaces this one, so every view loads for that organization.
fn switch_org(app: &adw::Application, state: &Rc<State>, org_id: &str) {
    if state.switching.get() {
        return;
    }
    let Some(window) = state.window.borrow().clone() else {
        return;
    };
    let current = window.orgs();
    let Some(org) = current.list.iter().find(|org| org.id == org_id).cloned() else {
        return;
    };
    let target = org.guest.then(|| org.id.clone());
    if *state.open_guest.borrow() == target {
        return;
    }
    if let Some(refusal) = busy_with_call(&window) {
        window.toast(&refusal);
        return;
    }
    let mut next = current.clone();
    next.activate(&org);
    // The next start opens the same org; Rusty Teams does not switch when that is not saved.
    if !state.arguments.demo
        && let Err(error) = next.save(&orgs::path())
    {
        log::warn!("{} not saved: {error}", orgs::ORGS_FILE);
        window.toast(&tr!(
            "Something went wrong: {file} not saved",
            file = orgs::ORGS_FILE,
        ));
        return;
    }
    state.switching.set(true);
    window.show_switching(&orgs::label(&org));
    let (app, state) = (app.clone(), state.clone());
    glib::spawn_future_local(async move {
        // Lets the progress show before the old session stops.
        glib::timeout_future(std::time::Duration::from_millis(150)).await;
        let backend = state.backend.borrow().clone();
        let refusal = busy_with_call(&window);
        let switched = match (backend, refusal) {
            (Some(backend), None) => backend.switch(&next).map_err(|error| error.to_string()),
            (None, _) => Err(gettext("no backend")),
            (_, Some(refusal)) => Err(refusal),
        };
        let (switched, events) = match switched {
            Ok(switched) => switched,
            Err(error) => {
                log::warn!("organization not opened: {error}");
                if !state.arguments.demo {
                    let _ = current.save(&orgs::path());
                }
                state.switching.set(false);
                window.hide_switching();
                window.toast(&tr!("Could not switch: {error}", error = error));
                return;
            }
        };
        let generation = state.generation.get() + 1;
        state.generation.set(generation);
        let previous = state.open_guest.replace(target.clone());
        state.drafts.borrow_mut().insert(previous, window.drafts());
        *state.backend.borrow_mut() = Some(switched.clone());
        let replacement = Window::new(
            &app,
            switched,
            next,
            state.settings.clone(),
            &menu(state.arguments.demo, TeamsContext::Work).upcast(),
        );
        if let Some(drafts) = state.drafts.borrow_mut().remove(&target) {
            replacement.set_drafts(drafts);
        }
        replace_window(&state, &window, replacement);
        state.switching.set(false);
        listen(&state, events, generation);
    });
}

/// `replacement` takes the place of `window`, at its size.
fn replace_window(state: &State, window: &Window, replacement: Rc<Window>) {
    let (width, height) = window.window.default_size();
    replacement.window.set_default_size(width, height);
    if window.window.is_maximized() {
        replacement.window.maximize();
    }
    replacement.window.present();
    *state.window.borrow_mut() = Some(replacement);
    sync_tray(state);
    window.window.set_hide_on_close(false);
    window.window.destroy();
}

/// Work Teams refused the account that signed in: it is a personal Microsoft account. The
/// account folder keeps the personal path from now on and the app goes over to it, as Rusty
/// Teams relaunches into it (`SwitchToPersonal`). The personal path has its own browser profile,
/// so Teams Free asks for a sign-in there once.
fn switch_to_personal(state: &Rc<State>) {
    if state.arguments.demo || state.switching.get() || state.open_guest.borrow().is_some() {
        return;
    }
    let (Some(window), Some(backend)) = (
        state.window.borrow().clone(),
        state.backend.borrow().clone(),
    ) else {
        return;
    };
    let Some(app) = window
        .window
        .application()
        .and_then(|app| app.downcast::<adw::Application>().ok())
    else {
        return;
    };
    if backend.context == TeamsContext::Personal {
        return;
    }
    log::info!("work Teams refused a personal account: trying the personal path");
    // Kept only once the personal sign-in works; until then the next start is work again.
    state.personal_trial.set(true);
    state.switching.set(true);
    window.show_switching(&gettext("your personal account"));
    // What the work backend still sends is dropped.
    let generation = state.generation.get() + 1;
    state.generation.set(generation);
    let state = state.clone();
    glib::spawn_future_local(async move {
        let retired = backend.clone();
        crate::runtime::run_blocking(move || retired.retire()).await;
        let (personal, events) =
            match backend::live::start(&Orgs::default(), TeamsContext::Personal) {
                Ok(started) => started,
                Err(error) => {
                    // The work backend is stopped: nothing is left to show.
                    log::error!("personal account not opened: {error}");
                    state.personal_trial.set(false);
                    state.backend.borrow_mut().take();
                    state.window.borrow_mut().take();
                    state.switching.set(false);
                    window.window.set_hide_on_close(false);
                    window.window.destroy();
                    fatal(&app, &error.to_string());
                    return;
                }
            };
        *state.backend.borrow_mut() = Some(personal.clone());
        let replacement = Window::new(
            &app,
            personal,
            Orgs::default(),
            state.settings.clone(),
            &menu(false, TeamsContext::Personal).upcast(),
        );
        replace_window(&state, &window, replacement);
        state.switching.set(false);
        listen(&state, events, generation);
    });
}

/// Rusty Teams' Switch account (`AppState::switch_account`): forgets whether the folder is work
/// or personal and asks for the email again. Rusty Teams relaunches for it; here the backend
/// stops and the email page replaces the window.
fn switch_account(app: &adw::Application, state: &Rc<State>) {
    if state.arguments.demo || state.switching.get() {
        return;
    }
    let Some(window) = state.window.borrow().clone() else {
        return;
    };
    let calls = window.calls();
    if calls.in_call() || calls.latest_ring().is_some() {
        window.toast(&gettext("Leave the call to switch accounts"));
        return;
    }
    account::clear();
    state.switching.set(true);
    state.personal_trial.set(false);
    state.generation.set(state.generation.get() + 1);
    state.open_guest.borrow_mut().take();
    state.drafts.borrow_mut().clear();
    window.show_switching(&gettext("another account"));
    let backend = state.backend.borrow_mut().take();
    let (app, state) = (app.clone(), state.clone());
    glib::spawn_future_local(async move {
        if let Some(backend) = backend {
            crate::runtime::run_blocking(move || backend.retire()).await;
        }
        state.window.borrow_mut().take();
        ask_for_email(&app, &state);
        window.window.set_hide_on_close(false);
        window.window.destroy();
        state.switching.set(false);
    });
}

/// Rusty Teams restarts for a switch, which would end a call; a ringing call would lose its
/// window here.
fn busy_with_call(window: &Window) -> Option<String> {
    let calls = window.calls();
    if calls.in_call() {
        Some(gettext("Leave the call to switch organizations"))
    } else if calls.latest_ring().is_some() {
        Some(gettext(
            "Answer or decline the call to switch organizations",
        ))
    } else {
        None
    }
}

/// Without a cache there is nothing to show: explain and let the user quit.
fn fatal(app: &adw::Application, detail: &str) {
    let page = adw::StatusPage::builder()
        .icon_name("dialog-error-symbolic")
        .title(gettext("Could Not Start"))
        .description(tr!(
            "The message cache could not be opened.\n\n{detail}",
            detail = detail,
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

fn quit_now(app: &adw::Application) {
    for window in app.windows() {
        window.set_visible(false);
    }
    app.quit();
}

/// Teams asks before quitting ends a call; the question shows on `parent`.
fn quit(app: &adw::Application, state: &State, parent: Option<gtk::Window>) {
    let calls = state.window.borrow().as_ref().map(|window| window.calls());
    let Some(calls) = calls.filter(|calls| calls.in_call()) else {
        quit_now(app);
        return;
    };
    let dialog = adw::AlertDialog::new(
        Some(&tr!("Quit {app}?", app = APP_NAME)),
        Some(&gettext("You are still in a call. Quitting hangs up.")),
    );
    dialog.add_responses(&[
        ("cancel", &gettext("Cancel")),
        ("quit", &gettext("Hang Up and Quit")),
    ]);
    dialog.set_response_appearance("quit", adw::ResponseAppearance::Destructive);
    dialog.set_close_response("cancel");
    let app = app.clone();
    dialog.connect_response(Some("quit"), move |_, _| {
        calls.hang_up_all();
        // Give the hangup a moment to reach Teams.
        let app = app.clone();
        glib::timeout_add_local_once(std::time::Duration::from_millis(1500), move || {
            quit_now(&app)
        });
    });
    dialog.present(parent.as_ref());
}

fn ring_action(
    name: &str,
    state: &Rc<State>,
    act: fn(&Rc<CallUi>, u64),
) -> gio::ActionEntry<adw::Application> {
    let state = state.clone();
    gio::ActionEntry::builder(name)
        .parameter_type(Some(glib::VariantTy::UINT64))
        .activate(move |_: &adw::Application, _, parameter| {
            let Some(ring_id) = parameter.and_then(|value| value.get::<u64>()) else {
                return;
            };
            if let Some(window) = state.window.borrow().as_ref() {
                act(&window.calls(), ring_id);
            }
        })
        .build()
}

fn add_actions(app: &adw::Application, state: &Rc<State>) {
    let quit = {
        let state = state.clone();
        gio::ActionEntry::builder("quit")
            .activate(move |app: &adw::Application, _, _| quit(app, &state, app.active_window()))
            .build()
    };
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
    // Meeting reminders: Join, and a click on the notification shows the calendar.
    let join_meeting = {
        let state = state.clone();
        gio::ActionEntry::builder("join-meeting-link")
            .parameter_type(Some(glib::VariantTy::STRING))
            .activate(move |_: &adw::Application, _, parameter| {
                let Some(link) = parameter.and_then(|value| value.get::<String>()) else {
                    return;
                };
                if let Some(window) = state.window.borrow().as_ref() {
                    window.calls().join_link(&link);
                }
            })
            .build()
    };
    let show_calendar = {
        let state = state.clone();
        gio::ActionEntry::builder("show-calendar")
            .activate(move |_: &adw::Application, _, _| {
                if let Some(window) = state.window.borrow().as_ref() {
                    window.window.present();
                    window.show_calendar();
                }
            })
            .build()
    };
    let switch_account_entry = {
        let state = state.clone();
        gio::ActionEntry::builder("switch-account")
            .activate(move |app: &adw::Application, _, _| switch_account(app, &state))
            .build()
    };
    let switch = {
        let state = state.clone();
        gio::ActionEntry::builder("switch-org")
            .parameter_type(Some(glib::VariantTy::STRING))
            .activate(move |app: &adw::Application, _, parameter| {
                if let Some(id) = parameter.and_then(|value| value.get::<String>()) {
                    switch_org(app, &state, &id);
                }
            })
            .build()
    };
    let accept = ring_action("accept-call", state, |calls, ring_id| {
        calls.accept(ring_id, AcceptMode::Audio)
    });
    let accept_video = ring_action("accept-video-call", state, |calls, ring_id| {
        calls.accept(ring_id, AcceptMode::Video)
    });
    let decline = ring_action("decline-call", state, |calls, ring_id| {
        calls.decline(ring_id)
    });
    let show_ring = ring_action("show-ring", state, |calls, ring_id| {
        calls.show_ring(ring_id)
    });
    app.add_action_entries([
        quit,
        about,
        preferences,
        open,
        join_meeting,
        show_calendar,
        switch,
        switch_account_entry,
        accept,
        accept_video,
        decline,
        show_ring,
    ]);
    // Teams' call shortcuts work in every window: the main one, the call and the ring.
    type CallKey = fn(&Rc<CallUi>);
    let call_keys: [(&str, &[&str], CallKey); 13] = [
        ("call-mute", &["<Control><Shift>m"], |calls| {
            calls.toggle_mute()
        }),
        ("call-camera", &["<Control><Shift>o"], |calls| {
            calls.toggle_camera()
        }),
        // Rusty Teams' "Toggle background blur", in a call.
        ("call-blur", &["<Control><Shift>p"], |calls| {
            calls.toggle_blur()
        }),
        ("call-share", &["<Control><Shift>e"], |calls| {
            calls.toggle_share()
        }),
        ("call-hang-up", &["<Control><Shift>h"], |calls| {
            calls.hang_up()
        }),
        ("call-hand", &["<Control><Shift>k"], |calls| {
            calls.toggle_hand()
        }),
        // Rusty Teams' "Toggle live captions".
        ("call-captions", &["<Alt><Shift>c"], |calls| {
            calls.toggle_captions()
        }),
        ("ring-accept", &["<Control><Shift>s"], |calls| {
            if let Some(ring_id) = calls.latest_ring() {
                calls.accept(ring_id, AcceptMode::Audio);
            }
        }),
        ("ring-accept-video", &["<Control><Shift>a"], |calls| {
            if let Some(ring_id) = calls.latest_video_ring() {
                calls.accept(ring_id, AcceptMode::Video);
            }
        }),
        ("ring-decline", &["<Control><Shift>d"], |calls| {
            if let Some(ring_id) = calls.latest_ring() {
                calls.decline(ring_id);
            }
        }),
        // Rusty Teams' "Zoom in on shared content" and its siblings: Alt+Shift+=, - and 0, also
        // by the symbols Shift gives those keys. Not by "=" itself: on German and Italian
        // layouts Shift+0 types it, and Alt+Shift+0 resets.
        ("call-zoom-in", &["<Alt><Shift>plus"], |calls| {
            calls.zoom_share(ZoomStep::In)
        }),
        (
            "call-zoom-out",
            &["<Alt><Shift>underscore", "<Alt><Shift>minus"],
            |calls| calls.zoom_share(ZoomStep::Out),
        ),
        (
            "call-zoom-reset",
            &["<Alt><Shift>parenright", "<Alt><Shift>0"],
            |calls| calls.zoom_share(ZoomStep::Reset),
        ),
    ];
    for (name, accels, act) in call_keys {
        let state = state.clone();
        let entry = gio::ActionEntry::builder(name)
            .activate(move |_: &adw::Application, _, _| {
                let calls = state.window.borrow().as_ref().map(|window| window.calls());
                if let Some(calls) = calls {
                    act(&calls);
                }
            })
            .build();
        app.add_action_entries([entry]);
        app.set_accels_for_action(&format!("app.{name}"), accels);
    }
    if state.arguments.demo {
        let state = state.clone();
        let demo_ring = gio::ActionEntry::builder("demo-incoming-call")
            .activate(move |_: &adw::Application, _, _| {
                if let Some(window) = state.window.borrow().as_ref() {
                    window.calls().demo_ring();
                }
            })
            .build();
        app.add_action_entries([demo_ring]);
    }
    app.set_accels_for_action("app.quit", &["<Control>q"]);
    app.set_accels_for_action("win.audio-call", &["<Alt><Shift>a"]);
    app.set_accels_for_action("win.video-call", &["<Alt><Shift>v"]);
    app.set_accels_for_action("win.shared", &["<Alt><Shift>s"]);
    app.set_accels_for_action("win.new-chat", &["<Control>n"]);
    app.set_accels_for_action("win.search", &["<Control>f"]);
    app.set_accels_for_action("win.mark-all-read", &["<Shift>Escape"]);
    app.set_accels_for_action("win.show-help-overlay", &["<Control>question"]);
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
        .developer_name("wolfanger")
        .developers(["wolfanger https://github.com/wolfanger"])
        .website("https://github.com/wolfanger/conflux")
        .issue_url("https://github.com/wolfanger/conflux/issues")
        .copyright(gettext("© 2026 wolfanger and Conflux contributors"))
        .comments(gettext(
            "An unofficial Microsoft Teams client.\n\nConflux is an independent community project and is not affiliated with, endorsed by, or sponsored by Microsoft. Microsoft Teams is a trademark of the Microsoft group of companies.",
        ))
        .license_type(gtk::License::MitX11)
        .build();
    // Translators: your name (and email), one translator per line; the About dialog lists them.
    let translators = gettext("translator-credits");
    if translators != "translator-credits" {
        about.set_translator_credits(&translators);
    }
    about.add_credit_section(
        Some(&gettext("Based on")),
        &[&format!(
            "{} https://github.com/danieldaeschle/rusty-teams",
            tr!(
                "{project} by Daniel Däschle and contributors",
                project = crate::BASED_ON,
            )
        )],
    );
    about.present(parent(state).as_ref());
}

fn show_preferences(state: &Rc<State>) {
    if let Some(window) = state.window.borrow().as_ref() {
        window.show_preferences(None);
    }
}
