//! The main window: sidebar and conversation in an `AdwNavigationSplitView` that collapses on
//! narrow widths, plus the first-run sign-in screen and the connection banner.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};

use super::calendar::CalendarUi;
use super::call::CallUi;
use super::chat_people::{ChatPeople, Doors, short};
use super::conversation::Conversation;
use super::new_chat::NewChat;
use super::sidebar::Sidebar;
use super::status::StatusMenu;
use super::thread::ThreadPane;
use super::{Context, Ctx, Target, thread_key};
use crate::backend::chat_list::ListChange;
use crate::backend::{Backend, Command, Connection, Event, Incoming, history};
use crate::format::Clock;
use crate::i18n::{gettext, tr};
use crate::open_link::LinkFetch;
use crate::orgs::{self, Marks, Orgs};
use crate::settings::Settings;

pub struct Window {
    pub window: adw::ApplicationWindow,
    context: Ctx,
    sidebar: Rc<Sidebar>,
    conversation: Rc<Conversation>,
    /// One of its threads beside it.
    thread: Rc<ThreadPane>,
    split: adw::NavigationSplitView,
    title: adw::WindowTitle,
    /// Who is in the open chat.
    people: Rc<ChatPeople>,
    content_stack: gtk::Stack,
    root_stack: gtk::Stack,
    welcome: adw::StatusPage,
    welcome_button: gtk::Button,
    welcome_spinner: adw::Spinner,
    banner: adw::Banner,
    toasts: adw::ToastOverlay,
    connection: RefCell<Connection>,
    /// The last answer was "offline": connecting again stays in sight until the next one.
    was_offline: Cell<bool>,
    /// The chat whose call buttons wait for Teams, and the wait.
    lookup: RefCell<Option<(String, glib::JoinHandle<()>)>>,
    settings: Rc<RefCell<Settings>>,
    /// The main menu's last section: Quit, while closing the window does not quit.
    quit: gio::Menu,
    calls: Rc<CallUi>,
    call_action: gio::SimpleAction,
    video_action: gio::SimpleAction,
    call_button: gtk::Button,
    video_button: gtk::Button,
    join_button: gtk::Button,
    meet_button: gtk::Button,
    /// Bumped on every conversation change, so a late running-meeting answer is dropped.
    join_check: Rc<Cell<u64>>,
    /// Recap, for a meeting chat with a recording (Teams' Recap tab).
    recap_button: gtk::Button,
    recap: Rc<RefCell<RecapState>>,
    /// Bumped on every conversation change, so a late listing of recordings is dropped.
    recap_check: Rc<Cell<u64>>,
    status: Rc<StatusMenu>,
    calendar: Rc<CalendarUi>,
    activity: Rc<super::activity::Activity>,
    content_root: gtk::Stack,
    new_chat: Rc<NewChat>,
    /// Who types where (from Teams' typing signals).
    typing: RefCell<crate::typing::Typing>,
    /// The account's organizations, the open one first among equals.
    orgs: RefCell<Orgs>,
    /// Unread chats and sign-in signs of the other organizations.
    marks: RefCell<Marks>,
    switching: adw::StatusPage,
    /// Mark All as Read runs: a second one waits for it to finish.
    marking_all: Cell<bool>,
    /// A clicked message link whose message is being fetched.
    pending_link: RefCell<Option<PendingLink>>,
}

/// Rusty Teams' `PendingLink`: the message a link opens, shown once a fetch brings it.
struct PendingLink {
    conversation_id: String,
    message_id: String,
    fallback_id: Option<String>,
    older: bool,
    since: std::time::Instant,
}

/// The open meeting chat's recordings, and those listed this session with the recording events
/// they were listed at.
#[derive(Default)]
struct RecapState {
    listed: crate::recap::Listed<(crate::recap::RecordingsKey, Vec<chatsvc::Occurrence>)>,
    shown: Vec<chatsvc::Occurrence>,
    /// The open chat's recordings are being listed: `shown` is not known yet.
    loading: bool,
    /// A recording's View Recap clicked while they were (its message id and link): acted on
    /// once the listing ends, or in the browser after [`RECAP_LIST_WAIT`].
    pending: Option<(String, String)>,
}

/// Rusty Teams' `conversation.notice.message_not_found`.
fn message_not_found() -> String {
    gettext("Could not find the message")
}

/// Why a message that had to be fetched does not show. `answered`: Teams did, without it.
fn message_missing(answered: bool, connection: &Connection) -> String {
    if answered && *connection == Connection::Online {
        message_not_found()
    } else {
        gettext("Could not load older messages. This needs a connection to Teams.")
    }
}

/// How long a View Recap clicked during the listing waits for it before the recording opens in
/// the browser.
const RECAP_LIST_WAIT: std::time::Duration = std::time::Duration::from_secs(8);

/// How often reminders are looked at, in seconds.
const REMINDER_TICK: u32 = 5;

pub fn notification_id(conversation_id: &str) -> String {
    crate::paths::notification_id(&format!("conversation-{conversation_id}"))
}

/// A mention in a channel has its own, so that the next post does not replace it.
pub fn mention_notification_id(channel_id: &str) -> String {
    crate::paths::notification_id(&format!("mention-{channel_id}"))
}

impl Window {
    pub fn new(
        app: &adw::Application,
        backend: Backend,
        orgs: Orgs,
        settings: Rc<RefCell<Settings>>,
        menu: &gio::Menu,
    ) -> Rc<Window> {
        let quit = gio::Menu::new();
        menu.append_section(None, &quit);
        let context = Context::new(backend, orgs.active_guest().is_some());
        let window = adw::ApplicationWindow::builder()
            .application(app)
            .title(crate::APP_NAME)
            .icon_name(crate::APP_ID)
            .default_width(1100)
            .default_height(740)
            .width_request(360)
            .height_request(320)
            .build();
        let personal = context.backend.context == crate::account::TeamsContext::Personal;
        // Gives the window `win.show-help-overlay` (Ctrl+?).
        #[allow(deprecated)]
        window.set_help_overlay(super::shortcuts::window(personal).as_ref());

        let status = StatusMenu::new(context.clone());
        let calls = CallUi::new(app, context.clone());
        let calendar = CalendarUi::new(context.clone(), calls.clone(), settings.clone());
        let activity = super::activity::Activity::new(context.clone());
        let sidebar = Sidebar::new(
            context.clone(),
            menu,
            status.button.upcast_ref(),
            &calendar.sidebar,
            activity.widget.upcast_ref(),
        );
        let sidebar_page = adw::NavigationPage::builder()
            .title(crate::APP_NAME)
            .tag("sidebar")
            .child(&sidebar.widget)
            .build();

        let conversation = Conversation::new(context.clone());
        let title = adw::WindowTitle::new("", "");
        let content_header = adw::HeaderBar::builder().title_widget(&title).build();
        let call_button = gtk::Button::builder()
            .icon_name("call-start-symbolic")
            .action_name("win.audio-call")
            .visible(false)
            .build();
        name_audio_call(&call_button, false, false);
        let video_button = gtk::Button::builder()
            .action_name("win.video-call")
            .visible(false)
            .build();
        show_video_call(&video_button, false, true);
        // Teams offers Join in every meeting chat; a running meeting turns it green. A header
        // bar button like its neighbours, so the title keeps its room in a narrow window.
        let join_button = gtk::Button::builder()
            .label(gettext("Join"))
            .can_shrink(true)
            .action_name("win.join-meeting")
            .valign(gtk::Align::Center)
            .css_classes(["suggested-action", "join-button"])
            .visible(false)
            .build();
        // Teams' Meet now in a channel's header: starts a channel meeting, while none runs.
        let meet_button = gtk::Button::builder()
            .child(
                &adw::ButtonContent::builder()
                    .icon_name("camera-web-symbolic")
                    .label(gettext("Meet Now"))
                    .can_shrink(true)
                    .build(),
            )
            .tooltip_text(gettext("Start a Meeting in This Channel"))
            .action_name("win.channel-meet-now")
            .visible(false)
            .build();
        // Teams' "Shared" tab of a chat: its files and links.
        let shared_button = gtk::Button::builder()
            .icon_name("folder-documents-symbolic")
            .tooltip_text(gettext("Shared Files and Links (Alt+Shift+S)"))
            .action_name("win.shared")
            .build();
        // Teams' Recap tab of a meeting chat with a recording.
        let recap_button = gtk::Button::builder()
            .icon_name("folder-videos-symbolic")
            .tooltip_text(crate::recap::title())
            .action_name("win.recap")
            .visible(false)
            .build();
        content_header.pack_end(&call_button);
        content_header.pack_end(&video_button);
        content_header.pack_end(&shared_button);
        let people = ChatPeople::new(context.clone());
        content_header.pack_end(&people.button);
        content_header.pack_end(&people.add);
        content_header.pack_end(&recap_button);
        content_header.pack_end(&join_button);
        content_header.pack_end(&meet_button);
        let shared_action = gio::SimpleAction::new("shared", None);
        shared_action.set_enabled(false);
        window.add_action(&shared_action);
        {
            let button = shared_button.clone();
            shared_action
                .connect_enabled_notify(move |action| button.set_visible(action.is_enabled()));
            shared_button.set_visible(false);
        }
        let call_action = gio::SimpleAction::new("audio-call", None);
        call_action.set_enabled(false);
        window.add_action(&call_action);
        let video_action = gio::SimpleAction::new("video-call", None);
        video_action.set_enabled(false);
        window.add_action(&video_action);
        let banner = adw::Banner::new("");
        let empty = adw::StatusPage::builder()
            .icon_name(super::chat_icon())
            .title(gettext("No Conversation Selected"))
            .description(if context.backend.capabilities().teams_and_channels {
                gettext("Pick a chat or a channel from the list")
            } else {
                gettext("Pick a chat from the list")
            })
            .build();
        let content_stack = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::Crossfade)
            .build();
        content_stack.add_named(&empty, Some("empty"));
        let thread = ThreadPane::new(context.clone(), conversation.clone());
        content_stack.add_named(&thread.widget, Some("conversation"));
        let new_chat = NewChat::new(context.clone());
        content_stack.add_named(&new_chat.widget, Some("new-chat"));
        let content_view = adw::ToolbarView::new();
        content_view.add_top_bar(&content_header);
        content_view.add_top_bar(&banner);
        content_view.set_content(Some(&content_stack));
        // The chat or the calendar, after the sidebar's tab. Only the shown one sets the width,
        // so the calendar's header does not keep the chat from narrowing.
        let content_root = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::Crossfade)
            .hhomogeneous(false)
            .build();
        content_root.add_named(&content_view, Some("chat"));
        content_root.add_named(&calendar.content, Some("calendar"));
        let content_page = adw::NavigationPage::builder()
            .title(gettext("Chat"))
            .tag("content")
            .child(&content_root)
            .build();

        let split = adw::NavigationSplitView::builder()
            .sidebar(&sidebar_page)
            .content(&content_page)
            .min_sidebar_width(280.0)
            .max_sidebar_width(380.0)
            .sidebar_width_fraction(0.3)
            .build();

        let welcome_spinner = adw::Spinner::builder()
            .width_request(32)
            .height_request(32)
            .build();
        let welcome_button = gtk::Button::builder()
            .label(gettext("Show Sign-In Window"))
            .halign(gtk::Align::Center)
            .css_classes(["pill", "suggested-action"])
            .visible(false)
            .build();
        let welcome_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(18)
            .build();
        welcome_box.append(&welcome_spinner);
        welcome_box.append(&welcome_button);
        let welcome = adw::StatusPage::builder()
            .icon_name(crate::APP_ID)
            .title(tr!("Welcome to {app}", app = crate::APP_NAME))
            .description(gettext("Connecting to Microsoft Teams…"))
            .child(&welcome_box)
            .build();
        // Preferences, About and Quit are there before the first chat is.
        let welcome_header = adw::HeaderBar::builder().show_title(false).build();
        welcome_header.pack_end(&super::menu_button(menu));
        let welcome_view = adw::ToolbarView::new();
        welcome_view.add_top_bar(&welcome_header);
        welcome_view.set_content(Some(&welcome));

        let root_stack = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::Crossfade)
            .build();
        root_stack.add_named(&welcome_view, Some("welcome"));
        root_stack.add_named(&split, Some("main"));
        // While the window switches to another organization.
        let switching = adw::StatusPage::builder()
            .child(
                &adw::Spinner::builder()
                    .width_request(32)
                    .height_request(32)
                    .build(),
            )
            .build();
        let switching_view = adw::ToolbarView::new();
        switching_view.add_top_bar(&adw::HeaderBar::builder().show_title(false).build());
        switching_view.set_content(Some(&switching));
        root_stack.add_named(&switching_view, Some("switching"));
        let toasts = adw::ToastOverlay::new();
        toasts.set_child(Some(&root_stack));
        window.set_content(Some(&toasts));

        // Beside the sidebar (at least 314 px, the width of its month) the calendar's full
        // header fits from about 780 px and shows its whole title from about 900: below that
        // the calendar takes its narrow form.
        let calendar_narrow = adw::Breakpoint::new(
            adw::BreakpointCondition::parse("max-width: 900sp").expect("valid condition"),
        );
        calendar.add_narrow_setters(&calendar_narrow);
        window.add_breakpoint(calendar_narrow);
        // Below 360 px for the content beside the sidebar, one pane at a time. The last
        // breakpoint that fits wins, so this one keeps the calendar narrow too.
        let breakpoint = adw::Breakpoint::new(
            adw::BreakpointCondition::parse("max-width: 680sp").expect("valid condition"),
        );
        breakpoint.add_setter(&split, "collapsed", Some(&true.to_value()));
        calendar.add_narrow_setters(&breakpoint);
        window.add_breakpoint(breakpoint);

        let this = Rc::new(Window {
            window,
            context,
            sidebar,
            conversation,
            thread,
            split,
            title,
            people,
            content_stack,
            root_stack,
            welcome,
            welcome_button,
            welcome_spinner,
            banner,
            toasts,
            connection: RefCell::new(Connection::Connecting),
            was_offline: Cell::new(false),
            lookup: RefCell::default(),
            settings,
            quit,
            calls,
            call_action,
            video_action,
            call_button: call_button.clone(),
            video_button: video_button.clone(),
            join_button,
            meet_button,
            join_check: Rc::default(),
            recap_button,
            recap: Rc::default(),
            recap_check: Rc::default(),
            status,
            calendar,
            activity,
            content_root,
            new_chat,
            typing: RefCell::default(),
            orgs: RefCell::new(orgs),
            marks: RefCell::default(),
            switching,
            marking_all: Cell::new(false),
            pending_link: RefCell::new(None),
        });
        // A guest org has no calendar for the account, like in Teams (Rusty Teams'
        // `calendar_available`), nor has a personal account here.
        let guest = this.orgs.borrow().active_guest().is_some();
        let calendar = !guest && this.context.backend.capabilities().calendar;
        this.sidebar.set_calendar_available(calendar);
        this.calendar.set_available(calendar);
        this.refresh_orgs();
        {
            let weak = Rc::downgrade(&this);
            this.calls.set_toast(move |toast| {
                if let Some(window) = weak.upgrade() {
                    window.toasts.add_toast(toast);
                }
            });
            let weak = Rc::downgrade(&this);
            this.status.set_toast(move |text| {
                if let Some(window) = weak.upgrade() {
                    window.toast(text);
                }
            });
            for (action, button, video) in [
                (&this.call_action, &call_button, false),
                (&this.video_action, &video_button, true),
            ] {
                let weak = Rc::downgrade(&this);
                action.connect_activate(move |_, _| {
                    if let Some(window) = weak.upgrade() {
                        window.call_open_chat(video);
                    }
                });
                let button = button.clone();
                action
                    .connect_enabled_notify(move |action| button.set_visible(action.is_enabled()));
            }
        }
        {
            let weak = Rc::downgrade(&this);
            this.calendar.set_toast(move |text| {
                if let Some(window) = weak.upgrade() {
                    // Server words and names, as written.
                    let toast = adw::Toast::builder().title(text).use_markup(false).build();
                    window.toasts.add_toast(toast);
                }
            });
            let weak = Rc::downgrade(&this);
            this.calendar.set_open_chat(move |id| {
                if let Some(window) = weak.upgrade() {
                    window.sidebar.show_page("chat");
                    window.open_id(id);
                }
            });
            let weak = Rc::downgrade(&this);
            this.calendar.set_show_view(move || {
                if let Some(window) = weak.upgrade()
                    && window.split.is_collapsed()
                {
                    // Narrow, the page title is what the back button and screen readers name.
                    if let Some(page) = window.split.content() {
                        page.set_title(&gettext("Calendar"));
                    }
                    window.split.set_show_content(true);
                }
            });
            let weak = Rc::downgrade(&this);
            this.sidebar.connect_page(move |page| {
                if let Some(window) = weak.upgrade() {
                    let calendar = page == "calendar";
                    window.content_root.set_visible_child_name(if calendar {
                        "calendar"
                    } else {
                        "chat"
                    });
                    window.calendar.set_shown(calendar);
                }
            });
        }
        let weak = Rc::downgrade(&this);
        this.window.connect_current_breakpoint_notify(move |_| {
            if let Some(window) = weak.upgrade()
                && let Some(target) = window.conversation.target()
            {
                window.show_video_button(window.callable(&target).1);
            }
        });
        this.add_meeting_actions();
        this.add_chat_actions();
        let (opens, starts, nexts, left) = (
            Rc::downgrade(&this),
            Rc::downgrade(&this),
            Rc::downgrade(&this),
            Rc::downgrade(&this),
        );
        this.people.connect(Doors {
            open_chat: Box::new(move |id| {
                if let Some(window) = opens.upgrade() {
                    window.open_id(id);
                }
            }),
            new_chat: Box::new(move |people| {
                if let Some(window) = starts.upgrade() {
                    window.show_new_chat();
                    window.new_chat.start_with(people);
                }
            }),
            next: Box::new(move |id| nexts.upgrade()?.sidebar.chat_after(id)),
            left: Box::new(move |id, next| {
                if let Some(window) = left.upgrade() {
                    window.chat_left_list(id, next);
                }
            }),
        });
        let weak = Rc::downgrade(&this);
        this.calls.set_leftover(move |id, body, files| {
            if let Some(window) = weak.upgrade() {
                window.conversation.restore_unsent(id, body, files);
            }
        });
        let weak = Rc::downgrade(&this);
        this.calls.set_voice_leftover(move |recorder| {
            if let Some(window) = weak.upgrade() {
                recorder.leave_to(window.recorder());
            }
        });
        this.connect_signals();
        this.apply_settings();
        this.sidebar.refresh();
        this.update_root();
        this
    }

    fn connect_signals(self: &Rc<Self>) {
        GtkWindowExt::set_focus(&self.window, Some(&self.sidebar.initial_focus));
        self.sidebar.capture_search_keys();
        // Push to talk works here too, as in Rusty Teams' main window.
        super::call::push_to_talk::connect(&self.window, Rc::downgrade(&self.calls));
        let weak = Rc::downgrade(self);
        self.activity
            .connect_open(move |conversation_id, message_id| {
                if let Some(window) = weak.upgrade() {
                    window.show_message(conversation_id, message_id);
                    // The feed stays in sight, for the next item.
                    window.sidebar.show_page("activity");
                }
            });
        let weak = Rc::downgrade(self);
        self.activity.connect_count(move |count| {
            if let Some(window) = weak.upgrade() {
                window.sidebar.set_activity_count(count);
            }
        });
        let weak = Rc::downgrade(self);
        self.sidebar
            .connect_found(move |conversation_id, message_id| {
                if let Some(window) = weak.upgrade() {
                    window.show_message(conversation_id, Some(message_id));
                    // The results stay in sight, for the next one.
                    window.sidebar.show_page("chat");
                }
            });
        let weak = Rc::downgrade(self);
        self.sidebar.connect_open(move |target, activated| {
            if let Some(window) = weak.upgrade() {
                window.open(target, activated);
            }
        });
        let weak = Rc::downgrade(self);
        self.sidebar.connect_hidden(move |chat, next| {
            if let Some(window) = weak.upgrade() {
                window.chat_hidden(chat, next);
            }
        });
        let weak = Rc::downgrade(self);
        self.welcome_button.connect_clicked(move |_| {
            if let Some(window) = weak.upgrade() {
                window.sign_in_or_go_home();
            }
        });
        let weak = Rc::downgrade(self);
        self.banner.connect_button_clicked(move |_| {
            let Some(window) = weak.upgrade() else {
                return;
            };
            let connection = window.connection.borrow().clone();
            if matches!(
                connection,
                Connection::SignIn | Connection::UnsupportedAccount | Connection::SignInFailed(_)
            ) {
                window.context.backend.send(Command::ShowSignIn);
            } else if matches!(connection, Connection::Offline(_))
                && orgs::back_to_home(&window.orgs.borrow()).is_none()
            {
                // Also while a try already runs, which the backend does not announce again.
                window.set_connection(Connection::Connecting);
                window.context.backend.send(Command::TryAgain);
            } else {
                window.sign_in_or_go_home();
            }
        });
        let weak = Rc::downgrade(self);
        self.window.connect_is_active_notify(move |window| {
            if window.is_active()
                && let Some(this) = weak.upgrade()
            {
                this.mark_read_if_seen();
                if let Some(target) = this.conversation.target() {
                    this.withdraw(&target.id);
                }
            }
        });
        let weak = Rc::downgrade(self);
        self.split.connect_show_content_notify(move |_| {
            if let Some(window) = weak.upgrade() {
                window.mark_read_if_seen();
            }
        });
    }

    pub fn apply_settings(&self) {
        let settings = self.settings.borrow();
        self.window.set_hide_on_close(settings.run_in_background);
        self.quit.remove_all();
        if settings.run_in_background {
            self.quit
                .append(Some(gettext("_Quit").as_str()), Some("app.quit"));
        }
        self.conversation
            .set_post_order(settings.channel_post_order);
    }

    /// GNOME's clock went from 24 to 12 hours or back: the times on screen follow.
    pub fn clock_changed(&self) {
        self.sidebar.refresh();
        self.conversation.clock_changed();
        self.thread.conversation.clock_changed();
        self.activity.reload();
        self.calendar.clock_changed();
        self.status.refresh();
        self.calls.clock_changed();
    }

    pub fn handle(&self, event: Event) {
        match event {
            Event::Orgs(list) => {
                let open_guest = self.orgs.borrow().active_guest().is_some();
                let changed = self.orgs.borrow_mut().replace_list(list);
                // The open guest org is gone from the account: home, as the next start would.
                let home = self
                    .orgs
                    .borrow()
                    .list
                    .iter()
                    .find(|org| !org.guest)
                    .cloned();
                if open_guest
                    && self.orgs.borrow().active_guest().is_none()
                    && let Some(home) = home
                {
                    let _ = WidgetExt::activate_action(
                        &self.window,
                        "app.switch-org",
                        Some(&home.id.to_variant()),
                    );
                }
                // Saved for the next start, as Rusty Teams' `take_org_list`; never in the demo.
                if changed
                    && !self.context.backend.demo
                    && let Err(error) = self.orgs.borrow().save(&orgs::path())
                {
                    log::warn!("{} not saved: {error}", orgs::ORGS_FILE);
                }
                if changed {
                    self.refresh_orgs();
                }
            }
            Event::OrgMessage {
                org_id,
                conversation_id,
            } => {
                if self.marks.borrow_mut().message(&org_id, &conversation_id) {
                    self.refresh_orgs();
                }
            }
            Event::OrgSignIn { org_id, needed } => {
                if self.marks.borrow_mut().sign_in(&org_id, needed) {
                    self.refresh_orgs();
                }
            }
            Event::OrgLiveBlocked { org_id, blocked } => {
                if self.marks.borrow_mut().live_blocked(&org_id, blocked) {
                    self.refresh_orgs();
                }
            }
            Event::Connection(connection) => {
                if matches!(connection, Connection::SignIn | Connection::SignInFailed(_)) {
                    // The next sign-in can be another user on the same browser: the chat
                    // service tokens are fetched again (Rusty Teams #1343).
                    chatsvc::forget_skype_tokens();
                }
                self.set_connection(connection);
            }
            // Mark All as Read changes every chat it marks: the list reloads once, when it ends.
            Event::SidebarChanged if self.marking_all.get() => {}
            Event::SidebarChanged => {
                self.sidebar.refresh();
                self.follow_channel();
                self.follow_chat();
                self.update_root();
            }
            Event::MessagesChanged(id) => {
                self.calls.chat_changed(&id);
                self.thread.messages_changed(&id);
                if !self.typing.borrow().is_empty() {
                    self.typing_answered(&id);
                }
                if self
                    .conversation
                    .target()
                    .is_some_and(|target| target.id == id)
                {
                    self.conversation.message_shown();
                    self.conversation.reload();
                    self.reveal_pending_link(&id);
                    self.mark_read_if_seen();
                    // A meeting starting or ending posts to its thread.
                    if let Some(target) = self.conversation.target() {
                        self.refresh_join(&target, false);
                    }
                }
            }
            Event::ReceiptsChanged(id) => {
                if id.is_none_or(|id| {
                    self.conversation
                        .target()
                        .is_some_and(|target| target.id == id)
                }) {
                    self.conversation.reload();
                }
            }
            Event::MarksChanged => {
                self.conversation.reload();
                self.thread.conversation.reload();
                self.calls.marks_changed();
            }
            Event::PinsChanged(id) => {
                let target = self.conversation.target();
                if target.is_some_and(|target| target.id == id) {
                    self.conversation.read_pins();
                } else if self.calls.shows_chat(&id) {
                    self.calls.read_pins();
                }
            }
            Event::UnreadMarkGone(id) => self.context.stop_keeping_unread(&id),
            Event::ActivityChanged => self.activity.reload(),
            Event::AvatarsChanged => {
                self.context.avatars_changed();
                self.status.identity_changed();
                self.sidebar.redraw();
                self.conversation.redraw();
                self.thread.conversation.redraw();
                self.calls.redraw_chat();
            }
            Event::Incoming(incoming) => self.notify(incoming),
            Event::OwnStatus(status) => {
                self.status.identity_changed();
                self.status.apply(status);
            }
            Event::StatusFailed(label) => self.status.failed(label),
            Event::PresenceChanged => {
                self.sidebar.presence_changed();
                if let Some(target) = self.conversation.target() {
                    self.show_presence(&target);
                }
            }
            Event::Ring(ring) => self.calls.on_ring(ring),
            Event::RingEnded { ring_id, kind } => self.calls.on_ring_ended(ring_id, kind),
            // The application replaces the window for it.
            Event::SwitchToPersonal => {}
            Event::Typing {
                conversation_id,
                user_id,
                name,
                active,
            } => {
                if self.context.me().as_deref() == Some(user_id.as_str()) {
                    return;
                }
                {
                    let mut typing = self.typing.borrow_mut();
                    if active {
                        // Their newest message so far: a newer one ends the typing.
                        let newest = self
                            .context
                            .backend
                            .store
                            .messages(&conversation_id, None, 20)
                            .unwrap_or_default()
                            .into_iter()
                            .filter(|record| record.sender_id.as_deref() == Some(user_id.as_str()))
                            .map(|record| record.created_at)
                            .max()
                            .unwrap_or(chrono::DateTime::<chrono::Utc>::MIN_UTC);
                        typing.start(
                            &conversation_id,
                            &user_id,
                            &name,
                            std::time::Instant::now(),
                            newest,
                        );
                    } else {
                        typing.stop(&conversation_id, &user_id);
                    }
                }
                self.show_typing();
            }
            Event::Failed(text) => self.toast(&text),
            Event::ChatCreated(id) => {
                if self.content_stack.visible_child_name().as_deref() == Some("new-chat") {
                    self.open_id(&id);
                }
            }
            Event::NewChatFailed { body, error } => {
                self.toasts.add_toast(
                    adw::Toast::builder()
                        .title(tr!("Chat not created: {error}", error = error))
                        .use_markup(false)
                        .timeout(6)
                        .build(),
                );
                self.new_chat.restore(&body);
            }
            Event::UploadProgress {
                conversation_id,
                file,
                percent,
            } => {
                if self
                    .conversation
                    .target()
                    .is_some_and(|target| target.id == conversation_id)
                {
                    self.conversation.show_upload(&file, percent);
                }
            }
            Event::SendFailed {
                conversation_id,
                reply,
                body,
                files,
                error,
            } => {
                if self
                    .conversation
                    .target()
                    .is_some_and(|target| target.id == conversation_id)
                {
                    self.conversation.hide_upload();
                }
                // Sent from the chat beside a call: it goes back there.
                if self
                    .calls
                    .restore_unsent(&conversation_id, &body, files.clone(), &error)
                {
                    return;
                }
                self.toasts.add_toast(
                    adw::Toast::builder()
                        .title(tr!("Message not sent: {error}", error = error))
                        .use_markup(false)
                        .timeout(6)
                        .build(),
                );
                let key = thread_key(&conversation_id, reply.thread_root_id.as_deref());
                let has_threads = self
                    .context
                    .backend
                    .store
                    .channel_threaded(&conversation_id);
                // A reply to a post was written in the channel's own box.
                let own_box = reply.thread_root_id.is_none()
                    || (conversation_id.ends_with(".tacv2") && !has_threads.unwrap_or(false));
                let (view, key) = if own_box {
                    (&self.conversation, conversation_id)
                } else {
                    (&self.thread.conversation, key)
                };
                if view.restore_unsent(&key, &body, files) {
                    view.restore_reply(&key, reply);
                }
            }
        }
    }

    /// First run without any cached chats shows the welcome page until the first sync.
    fn update_root(&self) {
        if self.root_stack.visible_child_name().as_deref() == Some("switching") {
            return;
        }
        let has_data = !self.sidebar.is_empty();
        self.root_stack
            .set_visible_child_name(if has_data { "main" } else { "welcome" });
        if has_data {
            return;
        }
        let connection = self.connection.borrow().clone();
        let (description, spinner, button) = match &connection {
            Connection::Connecting => (gettext("Connecting to Microsoft Teams…"), true, false),
            Connection::Online => (gettext("Loading your chats…"), true, false),
            Connection::SignIn => (
                if self.context.backend.context == crate::account::TeamsContext::Personal {
                    gettext(
                        "Sign in with your personal Microsoft account in the browser window that opened.",
                    )
                } else {
                    gettext(
                        "Sign in with your work or school account in the browser window that opened.",
                    )
                },
                true,
                true,
            ),
            Connection::NoBrowser(detail) => (
                tr!(
                    "{app} signs in to Teams through a browser that runs in the background. Install Chrome, Chromium, Edge, Brave, Vivaldi or Firefox, then start the app again.\n\n{detail}",
                    app = crate::APP_NAME,
                    detail = glib::markup_escape_text(detail),
                ),
                false,
                false,
            ),
            Connection::SignInFailed(detail) => (
                tr!(
                    "The browser window for the Teams sign-in did not open.\n\n{detail}",
                    detail = glib::markup_escape_text(detail),
                ),
                false,
                true,
            ),
            Connection::UnsupportedAccount => (
                // Shown while the app goes over to the personal path, or where it cannot (a guest
                // organization is open): Switch Account in the account menu does it by hand.
                gettext(
                    "Work Teams does not take this personal Microsoft account. Sign in with a work or school account, or choose Switch Account in the account menu to use it as a personal account.",
                ),
                false,
                true,
            ),
            Connection::Offline(detail) => (
                tr!(
                    "Could not reach Microsoft Teams. Trying again…\n\n{detail}",
                    detail = glib::markup_escape_text(detail),
                ),
                true,
                false,
            ),
        };
        // The description is Pango markup: the errors in it are escaped above.
        self.welcome.set_description(Some(&description));
        self.welcome_spinner.set_visible(spinner);
        // A guest org that has not loaded offers the way home, as Rusty Teams' splash does.
        match orgs::back_to_home(&self.orgs.borrow()) {
            Some((_, label)) => {
                self.welcome_button.set_label(&label);
                self.welcome_button.set_visible(true);
            }
            None => {
                self.welcome_button
                    .set_label(&gettext("Show Sign-In Window"));
                self.welcome_button.set_visible(button);
            }
        }
    }

    /// The banner's and the welcome page's button: in a guest org that cannot connect the way
    /// back to the home org (the plain sign-in window shows the home org's Teams), else the
    /// sign-in window.
    fn sign_in_or_go_home(&self) {
        match orgs::back_to_home(&self.orgs.borrow()) {
            Some((home, _)) => {
                let _ = WidgetExt::activate_action(
                    &self.window,
                    "app.switch-org",
                    Some(&home.to_variant()),
                );
            }
            None => self.context.backend.send(Command::ShowSignIn),
        }
    }

    /// The organizations in the account menu.
    fn refresh_orgs(&self) {
        let (rows, sign_in) = {
            let orgs = self.orgs.borrow();
            let marks = self.marks.borrow();
            (orgs::rows(&orgs, &marks), marks.any_needs_sign_in(&orgs))
        };
        self.status.set_orgs(&rows, sign_in);
        let home = self
            .orgs
            .borrow()
            .list
            .iter()
            .find(|org| !org.guest)
            .map(|org| org.id.clone());
        self.calls.set_home_tenant(home);
        self.update_root();
        self.update_banner();
    }

    pub fn drafts(&self) -> crate::backend::Drafts {
        let mut drafts = self.conversation.drafts();
        drafts.extend(self.thread.conversation.drafts());
        drafts
    }

    pub fn recorder(&self) -> &Rc<super::voice::Recorder> {
        &self.conversation.composer.recorder
    }

    /// Whether something you wrote is lost when the app restarts: a draft, a message being edited,
    /// a new chat's first message or a voice message.
    pub fn has_unsent(&self) -> bool {
        let new_chat = self.content_stack.visible_child_name().as_deref() == Some("new-chat");
        !self.drafts().is_empty()
            || self.conversation.composer.is_editing()
            || self.thread.conversation.composer.is_editing()
            || self.recorder().has_unsent()
            || (new_chat && !self.new_chat.composer.text().trim().is_empty())
    }

    pub fn set_drafts(&self, drafts: crate::backend::Drafts) {
        // Each view keeps its own: one that has both would bring back what the other sent.
        let (threads, own) = drafts
            .into_iter()
            .partition(|(key, _)| super::is_thread_key(key));
        self.thread.conversation.set_drafts(threads);
        self.conversation.set_drafts(own);
    }

    pub fn orgs(&self) -> Orgs {
        self.orgs.borrow().clone()
    }

    /// A toast with `text` as written (it may hold an error from the server).
    pub fn toast(&self, text: &str) {
        self.toasts
            .add_toast(adw::Toast::builder().title(text).use_markup(false).build());
    }

    /// Progress while the window switches, `title` saying to what.
    pub fn show_switching(&self, title: &str) {
        self.cancel_lookup();
        self.switching.set_title(title);
        self.root_stack.set_visible_child_name("switching");
    }

    /// The switch failed: back to what was shown.
    pub fn hide_switching(&self) {
        self.root_stack.set_visible_child_name("main");
        self.update_root();
    }

    fn set_connection(&self, connection: Connection) {
        if connection != Connection::Connecting {
            self.was_offline
                .set(matches!(connection, Connection::Offline(_)));
        }
        let came_online =
            connection == Connection::Online && *self.connection.borrow() != Connection::Online;
        *self.connection.borrow_mut() = connection;
        if came_online {
            self.calendar.refresh();
            self.sync_reminders();
            self.sync_saved();
            self.conversation.read_pins();
            self.calls.read_pins();
            // Asks again for an older page that failed.
            self.conversation.reload();
        }
        self.update_root();
        self.update_banner();
    }

    /// Reminders set on another device.
    fn sync_reminders(&self) {
        let backend = &self.context.backend;
        if !backend.capabilities().later {
            return;
        }
        let context = self.context.clone();
        glib::spawn_future_local(async move {
            if let Err(reason) = context.backend.sync_reminders().await {
                log::warn!("reminders not listed: {reason}");
            }
        });
    }

    /// The saved messages, for their marks.
    fn sync_saved(&self) {
        if !self.context.backend.capabilities().marks {
            return;
        }
        let context = self.context.clone();
        glib::spawn_future_local(async move {
            if let Err(reason) = context.backend.sync_saved().await {
                log::warn!("saved messages not listed: {reason}");
            }
        });
    }

    /// A notification for each reminder that came due; a click opens the message.
    fn notify_reminders(&self) {
        let due = self.context.backend.take_due_reminders(chrono::Utc::now());
        if due.is_empty() || !self.settings.borrow().notifications {
            return;
        }
        let Some(app) = self.window.application() else {
            return;
        };
        for reminder in due {
            let title = tr!(
                "Reminder: {name}",
                name = super::reminders::author(&reminder)
            );
            let notification = gio::Notification::new(&title);
            notification.set_body(Some(&reminder.preview));
            let (chat, message) = (&reminder.conversation_id, &reminder.message_id);
            notification.set_default_action_and_target_value(
                "app.open-message",
                Some(&(chat.as_str(), message.as_str()).to_variant()),
            );
            let id = crate::paths::notification_id(&format!("reminder-{chat}-{message}"));
            app.send_notification(Some(&id), &notification);
        }
    }

    pub fn show_reminders(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        super::reminders::show(&self.context, &self.window, move |chat, message| {
            if let Some(window) = weak.upgrade() {
                window.show_message(chat, Some(message));
            }
        });
    }

    pub fn show_saved(self: &Rc<Self>) {
        let (weak, here) = (Rc::downgrade(self), Rc::downgrade(self));
        super::saved::show(
            &self.context,
            &self.window,
            move |message| here.upgrade()?.place_of(message),
            move |message| {
                if let Some(window) = weak.upgrade() {
                    let id = &message.conversation_id;
                    window.show_marked(id, &message.message_id, &message.root_id);
                }
            },
        );
    }

    /// The chat or channel of a saved message.
    fn place_of(&self, message: &teams_core::SavedMessage) -> Option<String> {
        let store = &self.context.backend.store;
        let id = &message.conversation_id;
        if let Some((title, _)) = self.sidebar.chat_titles(id) {
            return Some(title);
        }
        let Some(channel) = store.channel(id).ok().flatten() else {
            let topic = message.topic.as_deref().map(str::trim);
            return topic.filter(|topic| !topic.is_empty()).map(str::to_owned);
        };
        let team = store.team(&channel.team_id).ok().flatten();
        Some(match team {
            Some(team) => format!("{} › {}", team.name, channel.name),
            None => channel.name,
        })
    }

    /// Opens a saved or pinned message, fetched when the cache lacks it. `root_id`: the post it is
    /// under, in a channel.
    pub fn show_marked(self: &Rc<Self>, conversation_id: &str, message_id: &str, root_id: &str) {
        self.pending_link.replace(None);
        self.open_id(conversation_id);
        let target = self.conversation.target();
        let Some(target) = target.filter(|target| target.id == conversation_id) else {
            self.toast(&gettext("Conversation not found"));
            return;
        };
        if self.conversation.reveal(message_id) {
            return;
        }
        let root = root_id.to_owned();
        let (fallback, fetch) = if target.channel {
            (Some(root.clone()), LinkFetch::Post { root_id: root })
        } else {
            (None, LinkFetch::Older)
        };
        self.wait_for_message(conversation_id, message_id, fallback, fetch);
    }

    fn update_banner(&self) {
        let connection = self.connection.borrow().clone();
        let (title, button) = match connection {
            Connection::Connecting if self.was_offline.get() => {
                self.banner.set_title(&gettext("Connecting…"));
                self.banner.set_button_label(None);
                self.banner.set_revealed(true);
                return;
            }
            Connection::Connecting | Connection::Online => {
                self.banner.set_revealed(false);
                return;
            }
            Connection::SignIn => (
                gettext("Sign in to Teams to keep receiving messages"),
                Some(gettext("Sign In")),
            ),
            Connection::UnsupportedAccount => (
                gettext("Work Teams does not take personal Microsoft accounts"),
                Some(gettext("Sign In")),
            ),
            // In a guest org the way home takes the only button.
            Connection::Offline(_) => (
                gettext("Offline. Showing saved messages"),
                orgs::back_to_home(&self.orgs.borrow())
                    .is_none()
                    .then(|| gettext("Try Again")),
            ),
            Connection::NoBrowser(_) => {
                (gettext("No browser for the Teams sign-in was found"), None)
            }
            Connection::SignInFailed(_) => (
                gettext("The sign-in window did not open"),
                Some(gettext("Try Again")),
            ),
        };
        // As Rusty Teams' banner: sign-in stays reachable; a guest org that cannot connect
        // also offers the way home, here where the banner has no other button.
        let home = orgs::back_to_home(&self.orgs.borrow()).map(|(_, label)| label);
        self.banner.set_title(&title);
        self.banner
            .set_button_label(button.as_deref().or(home.as_deref()));
        self.banner.set_revealed(true);
    }

    /// The open channel got another name, or is gone: deleted, left or with its team.
    fn follow_channel(&self) {
        let Some(target) = self.conversation.target().filter(|target| target.channel) else {
            return;
        };
        let store = &self.context.backend.store;
        // New Chat has the header to itself, with this conversation still behind it.
        let shown = self.content_stack.visible_child_name().as_deref() == Some("conversation");
        match store.channel(&target.id) {
            Ok(Some(channel)) => {
                self.conversation.access_changed();
                self.thread.conversation.access_changed();
                if !shown {
                    return;
                }
                let team = store.team(&channel.team_id).ok().flatten();
                self.title.set_title(&channel.name);
                if let Some(team) = team {
                    self.title.set_subtitle(&team.name);
                }
            }
            Ok(None) => {
                self.close_gone(&target.id);
            }
            Err(error) => log::warn!("open channel not read: {error}"),
        }
    }

    /// You left or hid a chat. If it was open, `next` takes its place.
    fn chat_left_list(&self, id: &str, next: Option<&str>) {
        let open = self.conversation.target();
        if open.is_none_or(|open| open.id != id) {
            return;
        }
        let shown = self.content_stack.visible_child_name();
        self.close_gone(id);
        // Narrow, you are back at the list. New Chat stays in front.
        if let Some(next) = next
            && shown.as_deref() == Some("conversation")
            && !self.split.is_collapsed()
            && self.sidebar.shows_chats()
        {
            self.open_id(next);
        }
    }

    /// Hiding a chat can be undone for as long as the notice shows.
    fn chat_hidden(&self, chat: store::ChatRecord, next: Option<&str>) {
        self.chat_left_list(&chat.id, next);
        let title = short(&self.sidebar.title_of(&chat));
        let toast = adw::Toast::builder()
            .title(tr!("\"{title}\" hidden", title = title))
            .use_markup(false)
            .button_label(gettext("Undo"))
            .build();
        let context = self.context.clone();
        toast.connect_button_clicked(move |_| {
            context.backend.send(Command::ListChat {
                chat_id: chat.id.clone(),
                change: ListChange::Shown(Box::new(chat.clone())),
                // A failure shows its own notice.
                done: async_channel::bounded(1).0,
            });
        });
        self.toasts.add_toast(toast);
    }

    /// The open conversation is no longer yours.
    fn close_gone(&self, id: &str) {
        self.thread.channel_gone(id);
        self.conversation.leave();
        // New Chat has the header to itself, with this conversation still behind it.
        if self.content_stack.visible_child_name().as_deref() != Some("conversation") {
            return;
        }
        self.people.show(None);
        self.title.set_title("");
        self.title.set_subtitle("");
        self.call_action.set_enabled(false);
        self.video_action.set_enabled(false);
        for button in [&self.meet_button, &self.join_button, &self.recap_button] {
            button.set_visible(false);
        }
        // The check of a running meeting that is on its way shows no button again.
        self.join_check.set(self.join_check.get() + 1);
        let shared = self.window.lookup_action("shared");
        if let Some(shared) = shared.and_downcast::<gio::SimpleAction>() {
            shared.set_enabled(false);
        }
        self.content_stack.set_visible_child_name("empty");
        self.split.set_show_content(false);
    }

    /// The open chat got another name or other people.
    fn follow_chat(&self) {
        let Some(target) = self.conversation.target().filter(|target| !target.channel) else {
            return;
        };
        let Some((title, subtitle)) = self.sidebar.chat_titles(&target.id) else {
            return;
        };
        self.conversation.retitle(&title, &subtitle);
        if self.content_stack.visible_child_name().as_deref() != Some("conversation") {
            return;
        }
        self.people.show(Some(&target));
        self.title.set_title(&title);
        if let Some(page) = self.split.content() {
            page.set_title(&title);
        }
        // A chat of two has the other one's status there.
        if !subtitle.is_empty() {
            self.title.set_subtitle(&subtitle);
        }
    }

    /// `activated`: clicked or Enter. A selection that only follows the arrow keys loads the
    /// conversation but does not leave the list when the window is narrow.
    fn open(&self, target: Target, activated: bool) {
        // A message link of another conversation no longer waits.
        let other = self
            .pending_link
            .borrow()
            .as_ref()
            .is_some_and(|pending| pending.conversation_id != target.id);
        if other {
            self.pending_link.replace(None);
        }
        if activated {
            self.split.set_show_content(true);
        }
        // Narrow, the page title is what the back button and screen readers name.
        if let Some(page) = self.split.content() {
            page.set_title(&target.title);
        }
        self.context.stop_keeping_unread(&target.id);
        let from_new_chat = self.content_stack.visible_child_name().as_deref() == Some("new-chat");
        if self.conversation.target().as_ref() == Some(&target) && !from_new_chat {
            // Marked as unread while it was open: clicked again, it is read.
            self.mark_read_if_seen();
            return;
        }
        let elsewhere = |(id, _): &(String, _)| *id != target.id;
        if self.lookup.borrow().as_ref().is_some_and(elsewhere) {
            self.cancel_lookup();
        }
        self.title.set_title(&target.title);
        self.title.set_subtitle(&target.subtitle);
        self.show_presence(&target);
        let (callable, room) = self.callable(&target);
        self.call_action.set_enabled(callable);
        self.video_action.set_enabled(callable || room);
        self.enable_calls();
        self.show_video_button(room);
        name_audio_call(&self.call_button, room, false);
        self.enable_shared();
        self.people.show(Some(&target));
        self.refresh_join(&target, true);
        self.refresh_recap(&target);
        self.content_stack.set_visible_child_name("conversation");
        self.thread.leave(&target.id);
        self.conversation.open(target.clone());
        self.withdraw(&target.id);
        self.mark_read_if_seen();
    }

    /// A chat's Shared files; a personal account reads no files.
    fn enable_shared(&self) {
        if let Some(action) = self
            .window
            .lookup_action("shared")
            .and_downcast::<gio::SimpleAction>()
        {
            action.set_enabled(self.context.backend.capabilities().files);
        }
    }

    /// A 1:1 chat's header says the other person's status under their name, as in Rusty Teams.
    fn show_presence(&self, target: &Target) {
        if target.channel {
            return;
        }
        let me = self.context.me();
        let Some(chat) = self.context.backend.store.chat(&target.id).ok().flatten() else {
            return;
        };
        let one_on_one = chat.kind.eq_ignore_ascii_case("oneOnOne");
        if !one_on_one || crate::calls::is_echo_chat(&chat) {
            return;
        }
        let Some(user_id) = chat
            .members
            .iter()
            .find(|member| member.user_id.as_deref() != me.as_deref())
            .and_then(|member| member.user_id.clone())
        else {
            return;
        };
        let presences = self
            .context
            .backend
            .presences(std::slice::from_ref(&user_id));
        let label = presences.get(&user_id).map_or("", |seen| seen.label);
        self.title
            .set_subtitle(&crate::status::presence_text(label));
    }

    /// Opens a conversation at a message (search, Activity, a reminder), or says why it cannot.
    pub fn show_message(self: &Rc<Self>, conversation_id: &str, message_id: Option<&str>) {
        self.pending_link.replace(None);
        self.open_id(conversation_id);
        let opened = self
            .conversation
            .target()
            .is_some_and(|target| target.id == conversation_id);
        let shown = opened && message_id.is_none_or(|id| self.conversation.reveal(id));
        if let Some(id) = message_id
            && opened
            && !shown
            && self.behind_gap(conversation_id, id)
        {
            self.wait_for_message(conversation_id, id, None, LinkFetch::Older);
        } else if !shown {
            self.toasts.add_toast(adw::Toast::new(&if opened {
                message_not_found()
            } else {
                gettext("Conversation not found")
            }));
        }
    }

    /// A Teams message link: the chat or channel opens at the message, fetched when the cache
    /// lacks it, as Rusty Teams' `open_message_link`; links to conversations the account does
    /// not list open in the browser.
    fn open_message_link(self: &Rc<Self>, link: &str) {
        let store = &self.context.backend.store;
        let jump = crate::open_link::link_jump(
            link,
            |id| self.sidebar.lists(id),
            |conversation_id, message_id| {
                store
                    .messages_by_id(conversation_id, &[message_id.to_owned()])
                    .is_ok_and(|found| found.contains_key(message_id))
                    && !self.behind_gap(conversation_id, message_id)
            },
        );
        let crate::open_link::LinkJump::Open {
            conversation_id,
            message_id,
            fallback_id,
            fetch,
        } = jump
        else {
            super::files::open_in_browser(&self.window, link);
            return;
        };
        self.pending_link.replace(None);
        self.open_id(&conversation_id);
        let Some(fetch) = fetch else {
            let shown = self.conversation.reveal(&message_id)
                || fallback_id.is_some_and(|root| self.conversation.reveal(&root));
            if !shown {
                self.toasts.add_toast(adw::Toast::new(&message_not_found()));
            }
            return;
        };
        self.wait_for_message(&conversation_id, &message_id, fallback_id, fetch);
    }

    /// Whether a chat has the message but hides it behind a gap. Channels hide nothing.
    fn behind_gap(&self, conversation_id: &str, message_id: &str) -> bool {
        self.sidebar.lists(conversation_id) == Some(false)
            && history::hides(&self.context.backend.store, conversation_id, message_id)
    }

    /// Fetches a message of the open conversation that it does not show yet, and shows it once it
    /// is there.
    fn wait_for_message(
        self: &Rc<Self>,
        conversation_id: &str,
        message_id: &str,
        fallback_id: Option<String>,
        fetch: LinkFetch,
    ) {
        let older = fetch == LinkFetch::Older;
        let since = std::time::Instant::now();
        match fetch {
            LinkFetch::Post { root_id } => self.context.backend.send(Command::OpenThread {
                channel_id: conversation_id.to_owned(),
                root_id,
            }),
            LinkFetch::Older => self.page_to_link(conversation_id, since),
        }
        self.pending_link.replace(Some(PendingLink {
            conversation_id: conversation_id.to_owned(),
            message_id: message_id.to_owned(),
            fallback_id,
            older,
            since,
        }));
        // A message that never comes says so, as Rusty Teams' expired link.
        let weak = Rc::downgrade(self);
        glib::timeout_add_local_once(crate::open_link::LINK_WAIT, move || {
            if let Some(window) = weak.upgrade() {
                let expired = window
                    .pending_link
                    .borrow()
                    .as_ref()
                    .is_some_and(|pending| pending.since == since);
                if expired {
                    window.link_failed(true);
                }
            }
        });
    }

    /// A chat reads older pages, one at a time, until the link's message (pending since `since`)
    /// shows, the wait for it ends, or the chat has no older page left.
    fn page_to_link(self: &Rc<Self>, conversation_id: &str, since: std::time::Instant) {
        let (weak, conversation_id) = (Rc::downgrade(self), conversation_id.to_owned());
        glib::spawn_future_local(async move {
            loop {
                let (sender, loaded) = async_channel::bounded(1);
                let Some(window) = weak.upgrade() else {
                    return;
                };
                window.context.backend.send(Command::LoadOlder {
                    conversation_id: conversation_id.clone(),
                    loaded: Some(sender),
                });
                drop(window);
                // Unanswered when the page failed or no account is connected: paging stops.
                let answered = loaded.recv().await.is_ok();
                let Some(window) = weak.upgrade() else {
                    return;
                };
                let waiting = |window: &Window| {
                    window
                        .pending_link
                        .borrow()
                        .as_ref()
                        .is_some_and(|pending| pending.since == since)
                };
                if waiting(&window) {
                    window.reveal_pending_link(&conversation_id);
                }
                if !waiting(&window) {
                    return;
                }
                // A page can bring nothing while older history is left (`load_older` walks a
                // cycle of empty pages or drops a stale link): only the engine's end of the
                // history stops paging.
                let older_left = answered
                    && window
                        .context
                        .backend
                        .store
                        .sync_state(&conversation_id)
                        .ok()
                        .flatten()
                        .is_some_and(|state| state.has_more);
                if !older_left {
                    window.link_failed(answered);
                    return;
                }
            }
        });
    }

    fn link_failed(&self, answered: bool) {
        self.pending_link.replace(None);
        let text = message_missing(answered, &self.connection.borrow());
        self.toasts.add_toast(adw::Toast::new(&text));
    }

    /// The pending link's conversation changed: its message (or a reply's post) is shown if it
    /// came. A chat's older pages are read by [`Self::page_to_link`].
    fn reveal_pending_link(&self, conversation_id: &str) {
        let Some((message_id, fallback_id, older)) = self
            .pending_link
            .borrow()
            .as_ref()
            .filter(|pending| pending.conversation_id == conversation_id)
            .map(|pending| {
                (
                    pending.message_id.clone(),
                    pending.fallback_id.clone(),
                    pending.older,
                )
            })
        else {
            return;
        };
        // Another change of the conversation (a new message) can come first: it waits on.
        let shown = self.conversation.reveal(&message_id)
            || (!older && fallback_id.is_some_and(|root| self.conversation.reveal(&root)));
        if shown {
            self.pending_link.replace(None);
        }
    }

    pub fn open_id(&self, id: &str) {
        if let Some(target) = self.sidebar.select(id) {
            self.sidebar.mark_open(&target);
            self.open(target, true);
        }
    }

    fn add_chat_actions(self: &Rc<Self>) {
        let search = gio::SimpleAction::new("search", None);
        let weak = Rc::downgrade(self);
        search.connect_activate(move |_, _| {
            if let Some(window) = weak.upgrade() {
                // Narrow, the sidebar is a page of its own.
                window.split.set_show_content(false);
                window.sidebar.start_search();
            }
        });
        self.window.add_action(&search);
        let new_chat = gio::SimpleAction::new("new-chat", None);
        new_chat.set_enabled(self.context.backend.capabilities().new_chat);
        let weak = Rc::downgrade(self);
        new_chat.connect_activate(move |_, _| {
            if let Some(window) = weak.upgrade() {
                window.show_new_chat();
            }
        });
        self.window.add_action(&new_chat);
        let mark_all = gio::SimpleAction::new("mark-all-read", None);
        let weak = Rc::downgrade(self);
        mark_all.connect_activate(move |action, _| {
            if let Some(window) = weak.upgrade() {
                window.mark_all_read(action);
            }
        });
        self.window.add_action(&mark_all);
        // Only the chat and channel lists have it, as Rusty Teams' "..." menu of each list; the
        // tab shown at start counts too.
        let weak = Rc::downgrade(self);
        let enable = move || {
            if let Some(window) = weak.upgrade() {
                mark_all.set_enabled(window.sidebar.shows_list() && !window.marking_all.get());
            }
        };
        enable();
        self.sidebar.connect_page(move |_| enable());
        let weak = Rc::downgrade(self);
        self.new_chat.set_open_chat(move |id| {
            if let Some(window) = weak.upgrade() {
                window.open_id(id);
            }
        });
        if self.context.backend.capabilities().later {
            let weak = Rc::downgrade(self);
            glib::timeout_add_seconds_local(REMINDER_TICK, move || {
                let Some(window) = weak.upgrade() else {
                    return glib::ControlFlow::Break;
                };
                window.notify_reminders();
                glib::ControlFlow::Continue
            });
        }
        // Typing signals stop coming when someone stops: forget them after a while.
        let weak = Rc::downgrade(self);
        glib::timeout_add_seconds_local(2, move || {
            let Some(window) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let changed = {
                let mut typing = window.typing.borrow_mut();
                !typing.is_empty() && typing.expire(std::time::Instant::now())
            };
            if changed {
                window.show_typing();
            }
            glib::ControlFlow::Continue
        });
    }

    /// Mark All as Read of the list shown (Rusty Teams' chat list menu and Shift+Escape, #1411),
    /// one run at a time. Behind a dialog or with only the conversation shown the list is not
    /// there to act on, as Rusty Teams' `act_on_list`.
    fn mark_all_read(self: &Rc<Self>, action: &gio::SimpleAction) {
        let list_hidden = self.split.is_collapsed() && self.split.shows_content();
        if self.marking_all.get() || self.window.visible_dialog().is_some() || list_hidden {
            return;
        }
        let Some((chat_ids, channels)) = self.sidebar.to_mark_read() else {
            return;
        };
        for id in &chat_ids {
            self.context.stop_keeping_unread(id);
        }
        self.marking_all.set(true);
        self.sidebar.set_marking_all(true);
        action.set_enabled(false);
        let (done, finished) = async_channel::bounded(1);
        self.context.backend.send(Command::MarkAllRead {
            chat_ids,
            channels,
            done,
        });
        let (weak, action) = (Rc::downgrade(self), action.clone());
        glib::spawn_future_local(async move {
            let _ = finished.recv().await;
            if let Some(window) = weak.upgrade() {
                window.marking_all.set(false);
                action.set_enabled(window.sidebar.shows_list());
                window.sidebar.set_marking_all(false);
                window.update_root();
            }
        });
    }

    fn show_new_chat(&self) {
        self.sidebar.show_page("chat");
        self.content_root.set_visible_child_name("chat");
        self.cancel_lookup();
        self.title.set_title(&gettext("New Chat"));
        self.people.show(None);
        self.title.set_subtitle("");
        self.call_action.set_enabled(false);
        self.video_action.set_enabled(false);
        self.join_button.set_visible(false);
        self.meet_button.set_visible(false);
        self.recap_check.set(self.recap_check.get() + 1);
        self.recap_button.set_visible(false);
        self.content_stack.set_visible_child_name("new-chat");
        self.split.set_show_content(true);
        self.new_chat.reset();
    }

    fn show_typing(&self) {
        if let Some(id) = self.calls.panel_chat() {
            let names = self.typing.borrow().names(&id);
            self.calls
                .set_chat_typing(crate::typing::label(&names).as_deref());
        }
        let Some(target) = self.conversation.target() else {
            return;
        };
        let names = self.typing.borrow().names(&target.id);
        self.conversation
            .set_typing(crate::typing::label(&names).as_deref());
    }

    /// A message from someone who was typing ends their typing.
    fn typing_answered(&self, conversation_id: &str) {
        let newest = self
            .context
            .backend
            .store
            .messages(conversation_id, None, 5)
            .unwrap_or_default();
        let mut changed = false;
        {
            let mut typing = self.typing.borrow_mut();
            for record in &newest {
                if let Some(sender) = record.sender_id.as_deref() {
                    changed |= typing.message_from(conversation_id, sender, record.created_at);
                }
            }
        }
        if changed {
            self.show_typing();
        }
    }

    /// The Calendar tab, e.g. from a meeting reminder.
    pub fn show_calendar(&self) {
        self.sidebar.show_page("calendar");
        self.split.set_show_content(true);
    }

    pub fn calls(&self) -> Rc<CallUi> {
        self.calls.clone()
    }

    /// Whether the chat has people to call (or is the Echo chat), and whether it is a group with a
    /// room to meet in: they get the call buttons, as in Teams. A personal account has no calls
    /// here.
    fn callable(&self, target: &Target) -> (bool, bool) {
        if target.channel || !self.context.backend.capabilities().calls {
            return (false, false);
        }
        let me = self.context.me();
        let chat = self.context.backend.store.chat(&target.id).ok().flatten();
        chat.map_or((false, false), |chat| {
            (
                crate::calls::plan_for_chat(&chat, me.as_deref()).is_some(),
                crate::calls::has_group_room(&chat, me.as_deref()),
            )
        })
    }

    /// Meet Now has its name beside the icon only in a wide window: the header must fit in 360 px.
    fn show_video_button(&self, room: bool) {
        let wide = self.window.current_breakpoint().is_none();
        show_video_call(&self.video_button, room, wide);
    }

    fn add_meeting_actions(self: &Rc<Self>) {
        if let Some(shared) = self
            .window
            .lookup_action("shared")
            .and_downcast::<gio::SimpleAction>()
        {
            let weak = Rc::downgrade(self);
            shared.connect_activate(move |_, _| {
                if let Some(window) = weak.upgrade()
                    && let Some(target) = window.conversation.target()
                {
                    super::files::show_shared(&window.context, &window.window, &target);
                }
            });
        }
        // A personal account has no meetings or recaps here: meeting links and recordings in
        // its messages open in the browser, as where these actions are missing.
        if !self.context.backend.capabilities().calls {
            return;
        }
        let join = gio::SimpleAction::new("join-meeting", None);
        let weak = Rc::downgrade(self);
        join.connect_activate(move |_, _| {
            if let Some(window) = weak.upgrade()
                && let Some(target) = window.conversation.target()
            {
                window.calls.join_chat_meeting(&target.id, &target.title);
            }
        });
        let meet_now = gio::SimpleAction::new("channel-meet-now", None);
        let weak = Rc::downgrade(self);
        meet_now.connect_activate(move |_, _| {
            if let Some(window) = weak.upgrade()
                && let Some(target) = window.conversation.target()
                && target.channel
            {
                window
                    .calls
                    .start_channel_meeting(&target.id, &target.title);
            }
        });
        self.window.add_action(&meet_now);
        let by_id = gio::SimpleAction::new("join-by-id", None);
        let weak = Rc::downgrade(self);
        by_id.connect_activate(move |_, _| {
            if let Some(window) = weak.upgrade() {
                window.calls.show_join_by_id(&window.window);
            }
        });
        // Teams meeting links in messages join here instead of in the browser.
        let link = gio::SimpleAction::new("join-link", Some(glib::VariantTy::STRING));
        let weak = Rc::downgrade(self);
        link.connect_activate(move |_, parameter| {
            if let (Some(window), Some(link)) =
                (weak.upgrade(), parameter.and_then(|value| value.str()))
            {
                window.calls.join_link(link);
            }
        });
        let recap = gio::SimpleAction::new("recap", None);
        let weak = Rc::downgrade(self);
        recap.connect_activate(move |_, _| {
            if let Some(window) = weak.upgrade()
                && let Some(target) = window.conversation.target()
            {
                window.open_recap(&target, 0);
            }
        });
        self.window.add_action(&recap);
        // A recording's line in the chat: (its message id, the recording's link).
        let recording = gio::SimpleAction::new(
            "recap-recording",
            Some(&<(String, String)>::static_variant_type()),
        );
        let weak = Rc::downgrade(self);
        recording.connect_activate(move |_, parameter| {
            if let (Some(window), Some((message_id, url))) = (
                weak.upgrade(),
                parameter.and_then(|value| value.get::<(String, String)>()),
            ) {
                window.open_recording(&message_id, &url);
            }
        });
        self.window.add_action(&recording);
        self.window.add_action(&join);
        self.window.add_action(&by_id);
        self.window.add_action(&link);
        // Teams message links in messages open that message here, as Rusty Teams' links do.
        let message_link = gio::SimpleAction::new("message-link", Some(glib::VariantTy::STRING));
        let weak = Rc::downgrade(self);
        message_link.connect_activate(move |_, parameter| {
            if let (Some(window), Some(link)) =
                (weak.upgrade(), parameter.and_then(|value| value.str()))
            {
                window.open_message_link(link);
            }
        });
        self.window.add_action(&message_link);
    }

    /// Join for meeting chats, green with a call icon while the meeting runs; channels and group
    /// chats show it only while a meeting or call runs there, as in Rusty Teams. `opened`: the
    /// conversation just opened, so what the buttons say is still another one's; a new message in
    /// the open one leaves them until the answer is in. Meet Now gives way to Join.
    fn refresh_join(&self, target: &Target, opened: bool) {
        let check = self.join_check.get() + 1;
        self.join_check.set(check);
        let calls = self.context.backend.capabilities().calls;
        let chat = (calls && !target.channel)
            .then(|| self.context.backend.store.chat(&target.id).ok().flatten())
            .flatten();
        let meeting_chat = chat
            .as_ref()
            .is_some_and(crate::calls::meeting::is_meeting_chat);
        let me = self.context.me();
        let group = chat
            .as_ref()
            .is_some_and(|chat| crate::calls::has_group_room(chat, me.as_deref()));
        if opened {
            self.meet_button.set_visible(false);
            self.video_button
                .set_visible(self.video_action.is_enabled());
            show_join(&self.join_button, meeting_chat, false);
        }
        if !calls || !(meeting_chat || group || target.channel) {
            return;
        }
        let calls = self.context.backend.calls.clone();
        let (id, button, meet_button, call_button, video_button, join_check) = (
            target.id.clone(),
            self.join_button.clone(),
            self.meet_button.clone(),
            self.call_button.clone(),
            self.video_button.clone(),
            self.join_check.clone(),
        );
        let channel = target.channel;
        glib::spawn_future_local(async move {
            let running = calls.running_meeting(&id).await;
            if join_check.get() == check {
                // Without an answer the button says what it said.
                let running = running.map_or_else(
                    |_| button.has_css_class("running"),
                    |running| running != crate::calls::Running::No,
                );
                show_join(&button, meeting_chat || running, running);
                meet_button.set_visible(channel && !running);
                if group {
                    video_button.set_visible(!running);
                    name_audio_call(&call_button, true, running);
                }
            }
        });
    }

    /// Recap for meeting chats with a recording, as Rusty Teams shows its tab. Listing walks the
    /// chat's messages, so it runs once per chat and session until a recording event arrives.
    fn refresh_recap(&self, target: &Target) {
        let check = self.recap_check.get() + 1;
        self.recap_check.set(check);
        self.recap_button.set_visible(false);
        {
            let mut recap = self.recap.borrow_mut();
            recap.shown.clear();
            recap.loading = false;
            recap.pending = None;
        }
        let backend = &self.context.backend;
        let meeting_chat = !target.channel
            && backend.capabilities().calls
            && backend
                .store
                .chat(&target.id)
                .ok()
                .flatten()
                .is_some_and(|chat| crate::calls::meeting::is_meeting_chat(&chat));
        if !meeting_chat {
            return;
        }
        let key = backend.recording_events(&target.id);
        let cached = self
            .recap
            .borrow()
            .listed
            .get(&target.id)
            .filter(|(listed_with, _)| Some(listed_with) == key.as_ref())
            .map(|(_, occurrences)| occurrences.clone());
        if let Some(occurrences) = cached {
            self.recap_button.set_visible(!occurrences.is_empty());
            self.recap.borrow_mut().shown = occurrences;
            return;
        }
        let (backend, id) = (backend.clone(), target.id.clone());
        let (button, state, recap_check) = (
            self.recap_button.clone(),
            self.recap.clone(),
            self.recap_check.clone(),
        );
        state.borrow_mut().loading = true;
        glib::spawn_future_local(async move {
            let listed = backend.recap_occurrences(&id).await;
            let current = recap_check.get() == check;
            let pending = {
                let mut state = state.borrow_mut();
                match listed {
                    Ok(occurrences) => {
                        if let Some(key) = key {
                            state.listed.insert(id, (key, occurrences.clone()));
                        }
                        if current {
                            button.set_visible(!occurrences.is_empty());
                            state.shown = occurrences;
                        }
                    }
                    Err(error) => log::debug!("recordings not listed: {error}"),
                }
                if current {
                    state.loading = false;
                    state.pending.take()
                } else {
                    None
                }
            };
            // A View Recap clicked meanwhile: now it is known where it goes.
            if let Some(pending) = pending {
                let _ = button.activate_action("win.recap-recording", Some(&pending.to_variant()));
            }
        });
    }

    /// A recording's line, as Rusty Teams' `open_recording`: the Recap at its meeting when the
    /// chat's Recap lists it, else the recording in the browser.
    /// Clicked while the chat's recordings are still being listed, it waits for the list, so it
    /// does not open the browser where a moment later it would open the Recap.
    fn open_recording(self: &Rc<Self>, message_id: &str, url: &str) {
        {
            let mut recap = self.recap.borrow_mut();
            if recap.loading {
                // One click waits: a later one takes its place.
                let pending = (message_id.to_owned(), url.to_owned());
                if recap.pending.replace(pending).is_none() {
                    self.give_up_on_recap_list();
                }
                return;
            }
        }
        let index = crate::recap::occurrence_of(&self.recap.borrow().shown, message_id);
        match (index, self.conversation.target()) {
            (Some(index), Some(target)) => self.open_recap(&target, index),
            _ if !url.is_empty() => super::files::open_in_browser(&self.window, url),
            _ => {}
        }
    }

    /// A listing that does not end leaves the waiting click to the browser.
    fn give_up_on_recap_list(self: &Rc<Self>) {
        let (weak, check) = (Rc::downgrade(self), self.recap_check.get());
        glib::timeout_add_local_once(RECAP_LIST_WAIT, move || {
            let Some(window) = weak.upgrade() else {
                return;
            };
            if window.recap_check.get() != check {
                return;
            }
            let pending = window.recap.borrow_mut().pending.take();
            if let Some((_, url)) = pending.filter(|(_, url)| !url.is_empty()) {
                super::files::open_in_browser(&window.window, &url);
            }
        });
    }

    /// The Recap with the meeting at `selected` picked.
    fn open_recap(&self, target: &Target, selected: usize) {
        let occurrences = self.recap.borrow().shown.clone();
        if occurrences.is_empty() {
            return;
        }
        let (state, button, recap_check) = (
            self.recap.clone(),
            self.recap_button.clone(),
            self.recap_check.clone(),
        );
        let (check, id) = (recap_check.get(), target.id.clone());
        let key = self.context.backend.recording_events(&id);
        let deleted = Box::new(move |remaining: Vec<chatsvc::Occurrence>| {
            let mut state = state.borrow_mut();
            match key {
                Some(key) => state.listed.insert(id.clone(), (key, remaining.clone())),
                None => state.listed.remove(&id),
            }
            if recap_check.get() == check {
                button.set_visible(!remaining.is_empty());
                state.shown = remaining;
            }
        });
        super::recap::show(
            &self.context,
            &self.window,
            target,
            occurrences,
            selected,
            deleted,
        );
    }

    /// The call buttons: with a call running, its window comes up instead. They wait while Teams
    /// is asked whether a call runs in the group.
    fn call_open_chat(self: &Rc<Self>, video: bool) {
        if self.calls.in_call() {
            self.calls.present();
            return;
        }
        // The shortcuts work also while the buttons wait.
        let waiting = self.lookup.borrow().is_some();
        let Some(target) = self.conversation.target().filter(|_| !waiting) else {
            return;
        };
        let (weak, calls, id) = (Rc::downgrade(self), self.calls.clone(), target.id.clone());
        let wait = glib::spawn_future_local(async move {
            let found = calls.look_up_chat(&id, video).await;
            let Some(window) = weak.upgrade() else {
                return;
            };
            window.lookup.take();
            window.enable_calls();
            if let Some((place, info)) = found {
                calls.place(place, &info);
            }
        });
        self.lookup.replace(Some((target.id, wait)));
        self.enable_calls();
    }

    /// The user left the chat whose call was being looked up: nobody there is called any more,
    /// and the buttons are the next chat's.
    fn cancel_lookup(&self) {
        if let Some((_, wait)) = self.lookup.take() {
            wait.abort();
        }
        self.enable_calls();
    }

    fn enable_calls(&self) {
        let free = self.lookup.borrow().is_none();
        for (button, action) in [
            (&self.call_button, &self.call_action),
            (&self.video_button, &self.video_action),
        ] {
            button.set_sensitive(free && action.is_enabled());
        }
    }

    pub fn show_preferences(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        super::preferences::show(
            &self.window,
            self.context.clone(),
            self.calls.clone(),
            self.settings.clone(),
            move || {
                if let Some(window) = weak.upgrade() {
                    window.apply_settings();
                }
            },
        );
    }

    /// What the tray shows: your status and the chats with new messages.
    pub fn tray_state(&self) -> crate::tray::State {
        let mut state = crate::tray::State::new(
            &self.status.current(),
            self.sidebar.unread_chats(),
            &chrono::Local::now(),
            Clock::current(),
        );
        state.without_status = !self.context.backend.capabilities().own_status;
        state
    }

    /// The dock's count, as Rusty Teams': new Activity and chats with new messages.
    pub fn badge_count(&self) -> usize {
        crate::badge::count(self.sidebar.activity_count(), self.sidebar.unread_chats())
    }

    /// A status picked in the tray, through the status menu's own action.
    pub fn status_action(&self, action: &str, target: Option<&glib::Variant>) {
        let _ = WidgetExt::activate_action(&self.status.button, action, target);
    }

    fn withdraw(&self, id: &str) {
        if let Some(app) = self.window.application() {
            app.withdraw_notification(&notification_id(id));
            app.withdraw_notification(&mention_notification_id(id));
        }
    }

    fn seeing(&self, id: &str) -> bool {
        self.window.is_visible()
            && self.window.is_active()
            && (!self.split.is_collapsed() || self.split.shows_content())
            && self
                .conversation
                .target()
                .is_some_and(|target| target.id == id)
    }

    fn unread(&self, id: &str) -> bool {
        let store = &self.context.backend.store;
        if let Ok(Some(chat)) = store.chat(id) {
            return chat.unread;
        }
        store
            .channel(id)
            .ok()
            .flatten()
            .is_some_and(|channel| channel.unread)
    }

    /// The open conversation counts as read when the window is in front and the newest message
    /// is in view.
    fn mark_read_if_seen(&self) {
        let Some(target) = self.conversation.target() else {
            return;
        };
        if self.seeing(&target.id)
            && self.conversation.at_bottom()
            && self.unread(&target.id)
            && !self.context.keeps_unread(&target.id)
        {
            self.context.backend.send(Command::MarkRead(target.id));
        }
    }

    fn notify(&self, incoming: Incoming) {
        let seen = self.seeing(&incoming.conversation_id)
            || self.calls.showing_chat(&incoming.conversation_id);
        if !self.settings.borrow().notifications || seen {
            return;
        }
        let Some(app) = self.window.application() else {
            return;
        };
        let notification = gio::Notification::new(&incoming.title);
        notification.set_body(Some(&incoming.body));
        notification.set_default_action_and_target_value(
            "app.open-conversation",
            Some(&incoming.conversation_id.to_variant()),
        );
        let id = match incoming.channel_mention {
            true => mention_notification_id(&incoming.conversation_id),
            false => notification_id(&incoming.conversation_id),
        };
        app.send_notification(Some(&id), &notification);
    }
}

/// The phone of a chat's header. In a `group` it rings all members, and says so; while a call is
/// `running` there it joins that one.
fn name_audio_call(button: &gtk::Button, group: bool, running: bool) {
    let name = match (group, running) {
        (true, false) => gettext("Ring Everyone in This Group"),
        (true, true) => gettext("Join the Running Call"),
        (false, _) => gettext("Audio Call"),
    };
    button.set_tooltip_text(Some(&format!("{name} (Alt+Shift+A)")));
    button.update_property(&[gtk::accessible::Property::Label(&name)]);
}

/// The camera of a chat's header: a video call, or a group chat's Meet Now (`room`), which rings
/// nobody and says so. `wide`: there is room for its name.
fn show_video_call(button: &gtk::Button, room: bool, wide: bool) {
    if room && wide {
        button.set_child(Some(
            &adw::ButtonContent::builder()
                .icon_name("camera-web-symbolic")
                .label(gettext("Meet Now"))
                .can_shrink(true)
                .build(),
        ));
    } else {
        button.set_icon_name("camera-web-symbolic");
    }
    button.set_tooltip_text(Some(&if room {
        gettext("Meet in This Chat Without Ringing Anyone (Alt+Shift+V)")
    } else {
        gettext("Video Call (Alt+Shift+V)")
    }));
}

/// The header's Join button; a running meeting turns it green with a call icon.
fn show_join(button: &gtk::Button, visible: bool, running: bool) {
    button.set_visible(visible);
    if running {
        button.set_child(Some(
            &adw::ButtonContent::builder()
                .icon_name("call-start-symbolic")
                .label(gettext("Join"))
                .can_shrink(true)
                .build(),
        ));
        button.add_css_class("running");
    } else {
        button.set_label(&gettext("Join"));
        button.remove_css_class("running");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_is_missing_only_when_teams_answered_without_it() {
        let offline = Connection::Offline(String::new());
        assert_eq!(
            message_missing(true, &Connection::Online),
            message_not_found()
        );
        for (answered, connection) in [
            (false, Connection::Online),
            (true, offline.clone()),
            (false, offline),
            (true, Connection::Connecting),
        ] {
            let text = message_missing(answered, &connection);
            assert!(text.contains("needs a connection"), "{text}");
        }
    }
}
