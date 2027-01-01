//! Left pane: Chat and Teams, switched with a view switcher, with search.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use adw::prelude::*;
use chrono::Local;
use gtk::{gdk, gio, glib, graphene, pango};
use store::{ChatRecord, FolderRecord, Sidebar as SidebarData};
use teams_core::FolderSort;

use super::teams::{self, ChannelRights, TeamMenu, Teams, notifications};
use super::{Ctx, Target, splice_diff};
use crate::backend::chat_list::ListChange;
use crate::backend::{Command, pins};
use crate::format::{self, Clock};
use crate::i18n::{gettext, pgettext, tr, trn};
use crate::status::presence_text;
use crate::system_lines;

#[derive(Debug, Clone, PartialEq, Eq)]
struct ChatItem {
    id: String,
    title: String,
    subtitle: String,
    preview: String,
    time: String,
    unread: bool,
    muted: bool,
    /// Listed first, under "Pinned".
    pinned: bool,
    meeting: bool,
    avatar_user: Option<String>,
    /// The other person of a 1:1 chat that is not muted gets a presence dot, as in Rusty Teams.
    presence_user: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ChannelItem {
    menu: ChannelRights,
    notifications: store::ChannelNotifications,
    id: String,
    name: String,
    unread: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TeamItem {
    menu: TeamMenu,
    id: String,
    name: String,
    channels: Vec<ChannelItem>,
}

#[derive(Debug, Clone)]
enum TeamRow {
    Team(String),
    Channel(Target),
}

fn chat_item(chat: &ChatRecord, me: Option<&str>) -> ChatItem {
    let one_on_one = chat.kind.eq_ignore_ascii_case("oneOnOne");
    let other = chat
        .members
        .iter()
        .find(|member| member.user_id.as_deref() != me);
    let mut title = chat.display_title();
    // teams-core's title of a chat without one.
    if title == "Chat" {
        title = other.map_or_else(|| gettext("Chat"), |other| other.display_name.clone());
    }
    let text = system_lines::chat_list_line(chat).unwrap_or_else(|| {
        chat.last_message_preview
            .as_deref()
            .map(format::one_line)
            .unwrap_or_default()
    });
    let mine = me.is_some() && chat.last_message_sender_id.as_deref() == me;
    let preview = if chat.last_message_deleted {
        gettext("This message has been deleted.")
    } else if text.is_empty() {
        String::new()
    } else if mine {
        tr!("You: {text}", text = text)
    } else if !one_on_one
        && let Some(name) = chat.last_message_sender_name.as_deref()
        && let Some(first) = name.split_whitespace().next()
    {
        tr!("{first}: {text}", first = first, text = text)
    } else {
        text
    };
    ChatItem {
        id: chat.id.clone(),
        subtitle: if one_on_one {
            String::new()
        } else {
            chat.member_summary.clone()
        },
        title,
        preview,
        time: chat
            .last_message_at
            .map(|at| format::list_time(at, Local::now(), Clock::current()))
            .unwrap_or_default(),
        unread: chat.unread,
        muted: chat.muted,
        // `pinned_first` knows.
        pinned: false,
        meeting: chat.kind.eq_ignore_ascii_case("meeting"),
        avatar_user: if teams_core::is_notes_chat(&chat.id) {
            // The chat with yourself has nobody else.
            me.map(str::to_owned)
        } else if one_on_one {
            other.and_then(|member| member.user_id.clone())
        } else {
            // A group's own picture is kept among those of people.
            chat.picture_url
                .as_deref()
                .filter(|_| chat.kind.eq_ignore_ascii_case("group"))
                .map(teams_core::chat_picture_key)
        },
        presence_user: (one_on_one && !chat.muted && !crate::calls::is_echo_chat(chat))
            .then(|| other.and_then(|member| member.user_id.clone()))
            .flatten(),
    }
}

/// Puts the pinned chats first: in the order of Teams' Favorites folder, or newest first like the
/// rest when the folder is sorted so in Teams.
fn pinned_first(mut chats: Vec<ChatItem>, favorites: Option<&FolderRecord>) -> Vec<ChatItem> {
    let Some(favorites) = favorites else {
        return chats;
    };
    let places: HashMap<&str, usize> = favorites
        .conversation_ids
        .iter()
        .enumerate()
        .map(|(place, id)| (id.as_str(), place))
        .collect();
    let custom = FolderSort::of(favorites.sort_type.as_deref()) == FolderSort::Custom;
    for chat in &mut chats {
        chat.pinned = places.contains_key(chat.id.as_str());
    }
    // Stable: what ties stays newest first.
    chats.sort_by_key(|chat| match places.get(chat.id.as_str()) {
        Some(place) => (false, if custom { *place } else { 0 }),
        None => (true, 0),
    });
    chats
}

/// On the rows of pinned chats. The headers go by it: while the list changes, a row's place does
/// not say yet which chat it shows.
const PINNED_CLASS: &str = "pinned";

/// The title above a row, given the row before it: none while no chat is pinned.
fn section_title(pinned: bool, before: Option<bool>) -> Option<String> {
    match (pinned, before) {
        (true, None) => Some(pgettext("chats", "Pinned")),
        (false, Some(true)) => Some(gettext("Chats")),
        _ => None,
    }
}

fn section_header(row: &gtk::ListBoxRow, before: Option<&gtk::ListBoxRow>) {
    let pinned = |row: &gtk::ListBoxRow| row.has_css_class(PINNED_CLASS);
    let title = section_title(pinned(row), before.map(pinned));
    let shown = row.header().and_downcast::<gtk::Label>();
    if shown.map(|label| label.label().to_string()) == title {
        return;
    }
    let header = title.map(|title| list_heading(&title));
    row.set_header(header.as_ref());
}

/// A title inside the chat list.
fn list_heading(title: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(title)
        .xalign(0.0)
        .margin_start(12)
        .margin_top(12)
        .margin_bottom(6)
        .css_classes(["heading", "dimmed"])
        .build()
}

/// Someone's presence on their chat's row.
struct PresenceDot {
    user_id: String,
    dot: glib::WeakRef<gtk::Box>,
    row: glib::WeakRef<gtk::ListBoxRow>,
    signs: Signs,
}

/// What a chat's row shows by signs only.
#[derive(Debug, Clone, Copy, Default)]
struct Signs {
    pinned: bool,
    unread: bool,
    muted: bool,
}

impl Signs {
    fn of(item: &ChatItem) -> Signs {
        Signs {
            pinned: item.pinned,
            unread: item.unread,
            muted: item.muted,
        }
    }
}

/// The signs for screen readers: "Pinned, Unread, Muted, Available".
fn spoken_signs(shown: Signs, presence: Option<&str>) -> String {
    let mut signs = Vec::new();
    if shown.pinned {
        signs.push(pgettext("chat", "Pinned"));
    }
    if shown.unread {
        signs.push(gettext("Unread"));
    }
    if shown.muted {
        signs.push(pgettext("muted chat", "Muted"));
    }
    signs.extend(
        presence
            .filter(|label| !label.is_empty())
            .map(presence_text),
    );
    signs.join(", ")
}

fn describe(row: &gtk::ListBoxRow, signs: &str) {
    if signs.is_empty() {
        row.reset_property(gtk::AccessibleProperty::Description);
    } else {
        row.update_property(&[gtk::accessible::Property::Description(signs)]);
    }
}

/// `general`: the id of a team's General channel, by the team's.
fn team_items(data: &SidebarData, general: impl Fn(&str) -> Option<String>) -> Vec<TeamItem> {
    data.teams
        .iter()
        .filter(|team| !team.hidden)
        .map(|team| {
            let general = general(&team.team.id);
            TeamItem {
                menu: teams::menu_of(team),
                id: team.team.id.clone(),
                name: team.team.name.clone(),
                channels: team
                    .channels
                    .iter()
                    .filter(|channel| !team.hidden_channel_ids.contains(&channel.id))
                    .map(|channel| ChannelItem {
                        menu: teams::rights_in(team, channel, general.as_deref()),
                        notifications: team.channel_notifications(&channel.id),
                        id: channel.id.clone(),
                        name: channel.name.clone(),
                        unread: channel.unread,
                    })
                    .collect(),
            }
        })
        .collect()
}

/// A chat or channel to pick (Forward), named as the lists name it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    pub target: Target,
    /// What a search matches: the title; "Team / Channel" for a channel.
    pub label: String,
    /// Rusty Teams' switcher line: "Chat", "Group chat, 4 participants" or the team's name.
    pub kind: String,
    /// The other person of a 1:1 chat, whose picture it shows.
    pub avatar_user: Option<String>,
    pub meeting: bool,
}

/// The chats as the list orders them (newest first), then the channels of the teams shown, as
/// Rusty Teams' `candidates_from`.
pub fn places(data: &SidebarData, me: Option<&str>) -> Vec<Place> {
    let chats = data.chats.iter().map(|chat| {
        let item = chat_item(chat, me);
        Place {
            label: item.title.clone(),
            kind: if chat.kind.eq_ignore_ascii_case("oneOnOne") {
                gettext("Chat")
            } else {
                trn!(
                    "Group chat, {count} participant",
                    "Group chat, {count} participants",
                    chat.members.len(),
                    count = chat.members.len(),
                )
            },
            avatar_user: item.avatar_user,
            meeting: item.meeting,
            target: Target {
                id: item.id,
                title: item.title,
                subtitle: item.subtitle,
                channel: false,
                thread_root: None,
            },
        }
    });
    let channels = team_items(data, |_| None).into_iter().flat_map(|team| {
        team.channels.into_iter().map(move |channel| Place {
            label: format!("{} / {}", team.name, channel.name),
            kind: team.name.clone(),
            avatar_user: None,
            meeting: false,
            target: Target {
                id: channel.id,
                title: channel.name,
                subtitle: team.name.clone(),
                channel: true,
                thread_root: None,
            },
        })
    });
    chats.chain(channels).collect()
}

fn matches(query: &str, text: &str) -> bool {
    query.is_empty() || text.to_lowercase().contains(query)
}

/// Gets the conversation and whether it was activated (click, Enter) rather than only selected.
type OpenHandler = Box<dyn Fn(Target, bool)>;
/// A found message was picked: its conversation and its id.
type FoundHandler = Box<dyn Fn(&str, &str)>;
type HiddenHandler = Box<dyn Fn(ChatRecord, Option<&str>)>;

/// Found messages listed at most.
const FOUND_LIMIT: usize = 40;
/// How close to the end of the chat list counts as at its end, in pixels.
const END_SLACK: f64 = 1.0;

/// Whether the chat list asks Teams for older chats, as Rusty Teams' `request_older_chats`: only
/// while Teams lists more (`has_more`) and no page loads.
fn wants_older_chats((has_more, loading): (bool, bool)) -> bool {
    has_more && !loading
}

/// Whether the end of the list, still in view, asks again: after a page finished loading or
/// once Teams lists more (Rusty Teams' `older_chats_trigger_resets`).
fn older_chats_ask_again(previous: (bool, bool), current: (bool, bool)) -> bool {
    let ((had_more, was_loading), (has_more, is_loading)) = (previous, current);
    (was_loading && !is_loading) || (!had_more && has_more)
}

/// What Mark All as Read marks on a tab, as Rusty Teams' `mark_list_read` (#1411): on Chat the
/// unread chats, muted ones too; on Teams every channel, through Teams' own "mark all channels
/// read". Nothing on the other tabs, nor on Chat while no chat is unread.
fn to_mark_read(page: &str, chats: &[ChatItem]) -> Option<(Vec<String>, bool)> {
    match page {
        "chat" => {
            let unread: Vec<String> = chats
                .iter()
                .filter(|chat| chat.unread)
                .map(|chat| chat.id.clone())
                .collect();
            (!unread.is_empty()).then_some((unread, false))
        }
        "teams" => Some((Vec::new(), true)),
        _ => None,
    }
}

/// Whether the end of a scrolled list is within a screen of the view, so the next page loads
/// before it shows (Rusty Teams' pre-fetch, 99454a26): scrolled near it, or short enough to need
/// no scrolling. Not before it has a size.
fn near_end(value: f64, upper: f64, page_size: f64) -> bool {
    page_size > 0.0 && value + 2.0 * page_size >= upper - END_SLACK
}

/// What a chat's menu does to its row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RowChange {
    Pinned(bool),
    Unread(bool),
    Muted(bool),
    Hidden,
}

impl RowChange {
    /// The actions of the menu, `chat.` and these names.
    const ACTIONS: [(&str, RowChange); 7] = [
        ("read", RowChange::Unread(false)),
        ("unread", RowChange::Unread(true)),
        ("pin", RowChange::Pinned(true)),
        ("unpin", RowChange::Pinned(false)),
        ("mute", RowChange::Muted(true)),
        ("unmute", RowChange::Muted(false)),
        ("hide", RowChange::Hidden),
    ];

    /// Whether the list shows it; `None`: the chat is not in the list.
    fn shows(self, item: Option<&ChatItem>) -> bool {
        item.is_none_or(|item| match self {
            RowChange::Pinned(pinned) => item.pinned == pinned,
            RowChange::Unread(unread) => item.unread == unread,
            RowChange::Muted(muted) => item.muted == muted,
            RowChange::Hidden => false,
        })
    }

    fn command(self, chat_id: String, done: async_channel::Sender<()>) -> Command {
        let change = match self {
            RowChange::Pinned(pinned) => {
                return Command::PinChat {
                    chat_id,
                    pinned,
                    done,
                };
            }
            RowChange::Unread(false) => ListChange::Read,
            RowChange::Unread(true) => ListChange::Unread,
            RowChange::Muted(muted) => ListChange::Muted(muted),
            RowChange::Hidden => ListChange::Hidden,
        };
        Command::ListChat {
            chat_id,
            change,
            done,
        }
    }
}

/// The entries of a chat's menu with their actions, in groups.
fn chat_menu_entries(item: &ChatItem) -> [Vec<(String, &'static str)>; 2] {
    let mut entries = Vec::new();
    if item.unread {
        entries.push((gettext("Mark as Read"), "chat.read"));
    } else if !item.time.is_empty() {
        // Without a message there is nothing to mark.
        entries.push((gettext("Mark as Unread"), "chat.unread"));
    }
    entries.push(if item.pinned {
        (gettext("Unpin Chat"), "chat.unpin")
    } else {
        (gettext("Pin Chat"), "chat.pin")
    });
    // Nobody else writes in the chat with yourself.
    if !teams_core::is_notes_chat(&item.id) {
        entries.push(if item.muted {
            (gettext("Unmute Chat"), "chat.unmute")
        } else {
            (gettext("Mute Chat"), "chat.mute")
        });
    }
    [entries, vec![(gettext("Hide Chat"), "chat.hide")]]
}

/// Where the keyboard focus was before a chat's menu opened.
enum MenuFrom {
    /// On a chat's row, which may be made again while the menu is open.
    Chat(String),
    /// Elsewhere, such as in the message being written.
    Widget(glib::WeakRef<gtk::Widget>),
}

pub struct Sidebar {
    pub widget: adw::ToolbarView,
    pub initial_focus: gtk::Widget,
    context: Ctx,
    stack: adw::ViewStack,
    search_bar: gtk::SearchBar,
    chat_model: gio::ListStore,
    chat_filtered: gtk::FilterListModel,
    chat_filter: gtk::CustomFilter,
    chat_items: RefCell<Vec<ChatItem>>,
    chat_list: gtk::ListBox,
    chat_scroller: gtk::ScrolledWindow,
    /// The chat changed last from its menu, until the list shows it so: its row is made again, and
    /// the keyboard focus goes with it.
    changing: RefCell<Option<(String, RowChange)>>,
    /// The menu of a chat opened last.
    chat_menu: RefCell<Option<gtk::PopoverMenu>>,
    /// What had the keyboard focus when a chat's menu opened, and gets it back.
    menu_from: RefCell<Option<MenuFrom>>,
    /// "Loading older chats" under the list while Teams' next page loads.
    older_row: gtk::Box,
    /// The last (more chats, loading) the engine told.
    older: Cell<(bool, bool)>,
    /// Frames the pending "is the end near" check has waited; `None` while none is pending.
    end_check: Cell<Option<u32>>,
    /// A page of older chats was asked for and has not answered: scrolling asks no more.
    older_asked: Cell<bool>,
    /// Mark All as Read runs: the list does not grow until it ends, so the end does not check.
    marking_all: Cell<bool>,
    team_list: gtk::ListBox,
    /// The menus of teams and channels, and what they open.
    team_menus: Teams,
    teams: RefCell<Vec<TeamItem>>,
    team_rows: RefCell<Vec<TeamRow>>,
    expanded: RefCell<HashSet<String>>,
    selected: RefCell<Option<String>>,
    query: Rc<RefCell<String>>,
    suppress: Cell<bool>,
    on_open: RefCell<Option<OpenHandler>>,
    activity_page: adw::ViewStackPage,
    calendar_page: adw::ViewStackPage,
    /// Messages found by the search, under the chats it finds.
    found_section: gtk::Box,
    found_list: gtk::ListBox,
    found: RefCell<Vec<store::SearchHit>>,
    on_found: RefCell<Option<FoundHandler>>,
    on_hidden: RefCell<Option<HiddenHandler>>,
    presence: RefCell<std::collections::HashMap<String, crate::status::Seen>>,
    /// The dots in the list, to repaint them without rebuilding the rows.
    dots: RefCell<Vec<PresenceDot>>,
    watched: RefCell<HashSet<String>>,
}

impl Sidebar {
    pub fn new(
        context: Ctx,
        menu: &gio::Menu,
        status: &gtk::Widget,
        calendar: &gtk::Widget,
        activity: &gtk::Widget,
    ) -> Rc<Sidebar> {
        let query = Rc::new(RefCell::new(String::new()));
        let chat_model = gio::ListStore::new::<glib::BoxedAnyObject>();
        let chat_filter = {
            let query = query.clone();
            gtk::CustomFilter::new(move |object| {
                let query = query.borrow();
                object
                    .downcast_ref::<glib::BoxedAnyObject>()
                    .is_some_and(|boxed| {
                        let item = boxed.borrow::<ChatItem>();
                        matches(&query, &item.title) || matches(&query, &item.subtitle)
                    })
            })
        };
        let chat_filtered =
            gtk::FilterListModel::new(Some(chat_model.clone()), Some(chat_filter.clone()));
        let chat_list = gtk::ListBox::builder()
            .css_classes(["navigation-sidebar"])
            .build();
        let chat_placeholder = adw::StatusPage::builder()
            .icon_name(super::chat_icon())
            .title(gettext("No Chats"))
            .css_classes(["compact"])
            .build();
        chat_list.set_placeholder(Some(&chat_placeholder));
        let team_list = gtk::ListBox::builder()
            .css_classes(["navigation-sidebar"])
            .build();
        team_list.set_placeholder(Some(
            &adw::StatusPage::builder()
                .icon_name("system-users-symbolic")
                .title(gettext("No Teams"))
                .css_classes(["compact"])
                .build(),
        ));

        let found_list = gtk::ListBox::builder()
            .css_classes(["navigation-sidebar"])
            .build();
        found_list.update_property(&[gtk::accessible::Property::Label(&gettext("Messages"))]);
        let found_section = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .visible(false)
            .build();
        found_section.append(&list_heading(&gettext("Messages")));
        found_section.append(&found_list);
        let older_row = gtk::Box::builder()
            .spacing(12)
            .halign(gtk::Align::Center)
            .margin_top(6)
            .margin_bottom(12)
            .visible(false)
            .build();
        older_row.append(&adw::Spinner::new());
        older_row.append(
            &gtk::Label::builder()
                .label(gettext("Loading older chats"))
                .css_classes(["dimmed"])
                .build(),
        );
        let chat_page = gtk::Box::new(gtk::Orientation::Vertical, 0);
        chat_page.append(&chat_list);
        chat_page.append(&older_row);
        chat_page.append(&found_section);
        let chat_scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&chat_page)
            .build();

        let create_team = gtk::Button::with_label(&gettext("Create Team…"));
        let join_team = gtk::Button::with_label(&gettext("Join Team…"));
        let team_actions = gtk::Box::builder()
            .homogeneous(true)
            .spacing(6)
            .margin_start(6)
            .margin_end(6)
            .margin_top(6)
            .margin_bottom(6)
            .build();
        for button in [&join_team, &create_team] {
            button.add_css_class("flat");
            team_actions.append(button);
        }
        let team_page = gtk::Box::new(gtk::Orientation::Vertical, 0);
        team_page.append(
            &gtk::ScrolledWindow::builder()
                .hscrollbar_policy(gtk::PolicyType::Never)
                .vexpand(true)
                .child(&team_list)
                .build(),
        );
        team_page.append(&team_actions);

        let team_menus = Teams::install(context.clone(), &team_list);

        // A personal account has only chats (Rusty Teams' rail hides the rest for it).
        let capabilities = context.backend.capabilities();
        let stack = adw::ViewStack::new();
        // First, as in Teams; the app still opens on Chat.
        let activity_page = stack.add_titled_with_icon(
            activity,
            Some("activity"),
            &gettext("Activity"),
            "preferences-system-notifications-symbolic",
        );
        activity_page.set_visible(capabilities.activity);
        stack.add_titled_with_icon(
            &chat_scroller,
            Some("chat"),
            &gettext("Chat"),
            &super::chat_icon(),
        );
        stack
            .add_titled_with_icon(
                &team_page,
                Some("teams"),
                &gettext("Teams"),
                "system-users-symbolic",
            )
            .set_visible(capabilities.teams_and_channels);
        let calendar_page = stack.add_titled_with_icon(
            calendar,
            Some("calendar"),
            &gettext("Calendar"),
            "x-office-calendar-symbolic",
        );
        stack.set_visible_child_name("chat");

        // Below the header bar, the full width of the sidebar.
        let switcher = adw::InlineViewSwitcher::builder()
            .stack(&stack)
            // Four tabs do not fit with their names in a sidebar: icons, the names as tooltips
            // and accessible names.
            .display_mode(adw::InlineViewSwitcherDisplayMode::Icons)
            .homogeneous(true)
            .margin_start(12)
            .margin_end(12)
            .margin_bottom(6)
            // Chat alone needs no switcher.
            .visible(capabilities.activity || capabilities.teams_and_channels)
            .build();
        let header = adw::HeaderBar::new();
        header.pack_start(status);
        let search_button = gtk::ToggleButton::builder()
            .icon_name("system-search-symbolic")
            .tooltip_text(gettext("Search (Ctrl+F)"))
            .build();
        header.pack_start(&search_button);
        header.pack_end(&super::menu_button(menu));
        header.pack_end(
            &gtk::Button::builder()
                .icon_name("document-edit-symbolic")
                .tooltip_text(gettext("New Chat (Ctrl+N)"))
                .action_name("win.new-chat")
                .visible(capabilities.new_chat)
                .build(),
        );
        let entry = gtk::SearchEntry::builder()
            .placeholder_text(if capabilities.teams_and_channels {
                gettext("Search chats and channels")
            } else {
                gettext("Search chats")
            })
            .hexpand(true)
            .build();
        let search_bar = gtk::SearchBar::builder()
            .child(&adw::Clamp::builder().child(&entry).build())
            .build();
        search_bar.connect_entry(&entry);
        search_button
            .bind_property("active", &search_bar, "search-mode-enabled")
            .bidirectional()
            .sync_create()
            .build();

        // Initial focus on the list would select (and open) its first chat at start.
        search_button.set_focus_on_click(false);
        let initial_focus = search_button.clone().upcast::<gtk::Widget>();
        let widget = adw::ToolbarView::new();
        widget.add_top_bar(&header);
        widget.add_top_bar(&switcher);
        widget.add_top_bar(&search_bar);
        widget.set_content(Some(&stack));

        let sidebar = Rc::new(Sidebar {
            widget,
            initial_focus,
            context,
            stack,
            search_bar,
            chat_model,
            chat_filtered,
            chat_filter,
            chat_items: RefCell::default(),
            chat_list,
            chat_scroller,
            changing: RefCell::default(),
            chat_menu: RefCell::default(),
            menu_from: RefCell::default(),
            older_row,
            older: Cell::new((false, false)),
            end_check: Cell::new(None),
            older_asked: Cell::new(false),
            marking_all: Cell::new(false),
            team_menus,
            team_list,
            teams: RefCell::default(),
            team_rows: RefCell::default(),
            expanded: RefCell::default(),
            selected: RefCell::default(),
            query,
            suppress: Cell::new(false),
            on_open: RefCell::default(),
            activity_page,
            calendar_page,
            found_section,
            found_list,
            found: RefCell::default(),
            on_found: RefCell::default(),
            on_hidden: RefCell::default(),
            presence: RefCell::default(),
            dots: RefCell::default(),
            watched: RefCell::default(),
        });

        let weak = Rc::downgrade(&sidebar);
        sidebar
            .chat_list
            .bind_model(Some(&sidebar.chat_filtered), move |object| {
                match (
                    weak.upgrade(),
                    object.downcast_ref::<glib::BoxedAnyObject>(),
                ) {
                    (Some(sidebar), Some(boxed)) => sidebar.chat_row(&boxed.borrow::<ChatItem>()),
                    _ => gtk::Label::new(None).upcast(),
                }
            });
        sidebar.chat_list.set_header_func(section_header);
        if sidebar.context.backend.capabilities().chat_menu {
            sidebar.add_chat_menu(&chat_page);
        }
        let weak = Rc::downgrade(&sidebar);
        // Selection follows the arrow keys, as in Teams. Activation as well: tapping the open
        // chat again must show it again when the window is narrow and only the list is visible.
        sidebar.chat_list.connect_row_selected(move |_, row| {
            if let (Some(sidebar), Some(row)) = (weak.upgrade(), row) {
                sidebar.chat_selected(row.index(), false);
            }
        });
        let weak = Rc::downgrade(&sidebar);
        sidebar.chat_list.connect_row_activated(move |_, row| {
            if let Some(sidebar) = weak.upgrade() {
                sidebar.chat_selected(row.index(), true);
            }
        });
        let weak = Rc::downgrade(&sidebar);
        let teams = sidebar.team_menus.clone();
        let near = sidebar.team_list.downgrade();
        create_team.connect_clicked(move |_| {
            if let Some(near) = near.upgrade() {
                teams.create_team(near.upcast_ref());
            }
        });
        let teams = sidebar.team_menus.clone();
        let near = sidebar.team_list.downgrade();
        join_team.connect_clicked(move |_| {
            if let Some(near) = near.upgrade() {
                teams.join_team(near.upcast_ref());
            }
        });
        sidebar.team_list.connect_row_activated(move |_, row| {
            if let Some(sidebar) = weak.upgrade() {
                sidebar.team_row_activated(row.index());
            }
        });
        let weak = Rc::downgrade(&sidebar);
        entry.connect_search_changed(move |entry| {
            if let Some(sidebar) = weak.upgrade() {
                *sidebar.query.borrow_mut() = entry.text().trim().to_lowercase();
                let searching = !sidebar.query.borrow().is_empty();
                let icon = if searching {
                    "system-search-symbolic".to_owned()
                } else {
                    super::chat_icon()
                };
                chat_placeholder.set_icon_name(Some(&icon));
                chat_placeholder.set_title(&if searching {
                    gettext("No Results")
                } else {
                    gettext("No Chats")
                });
                sidebar.chat_filter.changed(gtk::FilterChange::Different);
                sidebar.reselect_chat();
                sidebar.rebuild_teams();
                sidebar.find_messages();
            }
        });
        // Chats arriving while searching: the list shows again if one matches.
        let weak = Rc::downgrade(&sidebar);
        sidebar
            .chat_filtered
            .connect_items_changed(move |model, _, _, _| {
                if let Some(sidebar) = weak.upgrade() {
                    let found = !sidebar.found.borrow().is_empty();
                    sidebar.chat_list.set_visible(model.n_items() > 0 || !found);
                }
            });
        let weak = Rc::downgrade(&sidebar);
        sidebar
            .chat_scroller
            .vadjustment()
            .connect_value_changed(move |adjustment| {
                if let Some(sidebar) = weak.upgrade()
                    && near_end(
                        adjustment.value(),
                        adjustment.upper(),
                        adjustment.page_size(),
                    )
                {
                    sidebar.request_older_chats();
                }
            });
        let weak = Rc::downgrade(&sidebar);
        sidebar.found_list.connect_row_activated(move |_, row| {
            let Some(sidebar) = weak.upgrade() else {
                return;
            };
            let hit = sidebar.found.borrow().get(row.index() as usize).cloned();
            if let (Some(hit), Some(handler)) = (hit, sidebar.on_found.borrow().as_ref()) {
                handler(&hit.conversation_id, &hit.message_id);
            }
        });
        sidebar
    }

    /// New activity on the Activity tab's badge, as Teams' bell count.
    /// Hides the Calendar tab, for a guest org.
    pub fn set_calendar_available(&self, available: bool) {
        self.calendar_page.set_visible(available);
    }

    /// Chats with new messages, muted ones left out (Rusty Teams' `unread_chat_count`).
    pub fn unread_chats(&self) -> usize {
        self.chat_items
            .borrow()
            .iter()
            .filter(|chat| chat.unread && !chat.muted)
            .count()
    }

    /// The new Activity items, as the Activity tab's badge shows them.
    pub fn activity_count(&self) -> u32 {
        self.activity_page.badge_number()
    }

    pub fn set_activity_count(&self, count: u32) {
        self.activity_page.set_badge_number(count);
        self.activity_page.set_needs_attention(count > 0);
    }

    /// Ctrl+F: the search bar, its entry focused (a second Ctrl+F selects what is typed).
    pub fn start_search(&self) {
        self.search_bar.set_search_mode(true);
        if let Some(entry) = self
            .search_bar
            .child()
            .and_downcast::<adw::Clamp>()
            .and_then(|clamp| clamp.child())
        {
            entry.grab_focus();
        }
    }

    pub fn connect_found(&self, handler: impl Fn(&str, &str) + 'static) {
        *self.on_found.borrow_mut() = Some(Box::new(handler));
    }

    /// A chat was hidden from its menu, with the one that takes its place.
    pub fn connect_hidden(&self, handler: impl Fn(ChatRecord, Option<&str>) + 'static) {
        *self.on_hidden.borrow_mut() = Some(Box::new(handler));
    }

    /// A chat's title as the list shows it.
    pub fn title_of(&self, chat: &ChatRecord) -> String {
        chat_item(chat, self.context.me().as_deref()).title
    }

    /// Messages that hold every word searched for (from the cache, best match first, newer ones
    /// ahead of older ones), listed under the chats. Two letters at least: one finds nearly
    /// everything.
    fn find_messages(&self) {
        let query = self.query.borrow().clone();
        let hits = if query.chars().count() < 2 {
            Vec::new()
        } else {
            self.context
                .backend
                .store
                .best_messages(&query, FOUND_LIMIT)
                .unwrap_or_else(|error| {
                    log::warn!("messages not searched: {error}");
                    Vec::new()
                })
        };
        self.found_list.remove_all();
        for hit in &hits {
            self.found_list.append(&self.found_row(hit));
        }
        self.found_section.set_visible(!hits.is_empty());
        // Messages found, no chat: the list's "No Results" would say the opposite.
        let chats = self.chat_filtered.n_items() > 0;
        self.chat_list.set_visible(chats || hits.is_empty());
        *self.found.borrow_mut() = hits;
    }

    /// Where a message is: a chat's name, or a channel and its team.
    fn place_of(&self, conversation_id: &str) -> String {
        if let Some(item) = self
            .chat_items
            .borrow()
            .iter()
            .find(|item| item.id == conversation_id)
        {
            return item.title.clone();
        }
        self.teams
            .borrow()
            .iter()
            .find_map(|team| {
                team.channels
                    .iter()
                    .find(|channel| channel.id == conversation_id)
                    .map(|channel| format!("{} \u{2022} {}", channel.name, team.name))
            })
            .unwrap_or_default()
    }

    fn found_row(&self, hit: &store::SearchHit) -> gtk::ListBoxRow {
        let sender = gtk::Label::builder()
            .label(
                hit.sender_name
                    .clone()
                    .unwrap_or_else(|| gettext("Unknown")),
            )
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(pango::EllipsizeMode::End)
            .css_classes(["heading"])
            .build();
        let time = gtk::Label::builder()
            .label(format::list_time(
                hit.created_at,
                Local::now(),
                Clock::current(),
            ))
            .css_classes(["caption", "dimmed", "numeric"])
            .build();
        let top = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        top.append(&sender);
        top.append(&time);
        let place = self.place_of(&hit.conversation_id);
        let place = gtk::Label::builder()
            // A one-to-one chat is named after the sender: once is enough.
            .visible(Some(place.as_str()) != hit.sender_name.as_deref())
            .label(place)
            .xalign(0.0)
            .ellipsize(pango::EllipsizeMode::End)
            .css_classes(["caption", "dimmed"])
            .build();
        let snippet = gtk::Label::builder()
            .label(snippet_markup(&hit.snippet))
            .use_markup(true)
            .xalign(0.0)
            .wrap(true)
            .wrap_mode(pango::WrapMode::WordChar)
            .lines(2)
            .ellipsize(pango::EllipsizeMode::End)
            .build();
        let content = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(2)
            .margin_top(6)
            .margin_bottom(6)
            .build();
        content.append(&top);
        content.append(&place);
        content.append(&snippet);
        gtk::ListBoxRow::builder().child(&content).build()
    }

    /// The visible tab changed: "chat", "teams" or "calendar".
    pub fn connect_page(&self, handler: impl Fn(&str) + 'static) {
        self.stack.connect_visible_child_name_notify(move |stack| {
            handler(stack.visible_child_name().as_deref().unwrap_or_default());
        });
    }

    /// Whether the tab shown is the chat or the channel list.
    pub fn shows_list(&self) -> bool {
        matches!(
            self.stack.visible_child_name().as_deref(),
            Some("chat" | "teams")
        )
    }

    /// What Mark All as Read marks on the tab shown: the chats, and whether every channel.
    pub fn to_mark_read(&self) -> Option<(Vec<String>, bool)> {
        to_mark_read(
            self.stack
                .visible_child_name()
                .as_deref()
                .unwrap_or_default(),
            &self.chat_items.borrow(),
        )
    }

    pub fn show_page(&self, name: &str) {
        self.stack.set_visible_child_name(name);
    }

    pub fn connect_open(&self, handler: impl Fn(Target, bool) + 'static) {
        *self.on_open.borrow_mut() = Some(Box::new(handler));
    }

    /// Typing while the sidebar has focus starts a search; the conversation keeps its keys.
    pub fn capture_search_keys(&self) {
        self.search_bar.set_key_capture_widget(Some(&self.widget));
    }

    fn open(&self, target: Target, activated: bool) {
        *self.selected.borrow_mut() = Some(target.id.clone());
        if let Some(handler) = self.on_open.borrow().as_ref() {
            handler(target, activated);
        }
    }

    fn chat_row(&self, item: &ChatItem) -> gtk::Widget {
        let row = gtk::ListBoxRow::new();
        row.update_property(&[gtk::accessible::Property::Label(&tr!(
            "{name}, {time}: {text}",
            name = item.title,
            time = item.time,
            text = item.preview,
        ))]);
        if item.pinned {
            row.add_css_class(PINNED_CLASS);
        }
        describe(&row, &spoken_signs(Signs::of(item), None));
        let avatar = if item.meeting {
            let avatar = adw::Avatar::new(40, Some(&item.title), false);
            avatar.set_icon_name(Some("x-office-calendar-symbolic"));
            avatar
        } else {
            // Your own chat is titled "Name (You)"; the initials are those of the name.
            let me = self.context.backend.my_name();
            let name = me.filter(|_| teams_core::is_notes_chat(&item.id));
            let name = name.as_deref().unwrap_or(&item.title);
            self.context.avatar(item.avatar_user.as_deref(), name, 40)
        };
        let avatar: gtk::Widget = match &item.presence_user {
            Some(user_id) => {
                let dot = super::status::dot(12);
                let overlay = super::status::with_dot(&avatar, &dot);
                let dot = PresenceDot {
                    user_id: user_id.clone(),
                    dot: dot.downgrade(),
                    row: row.downgrade(),
                    signs: Signs::of(item),
                };
                self.paint_dot(&dot);
                self.dots.borrow_mut().push(dot);
                overlay.upcast()
            }
            None => avatar.upcast(),
        };
        let title = gtk::Label::builder()
            .label(&item.title)
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(pango::EllipsizeMode::End)
            .build();
        if item.unread {
            title.add_css_class("heading");
        }
        let time = gtk::Label::builder()
            .label(&item.time)
            .css_classes(["caption", "dimmed"])
            .build();
        let top = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        top.append(&title);
        top.append(&time);
        let preview = gtk::Label::builder()
            .label(&item.preview)
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(pango::EllipsizeMode::End)
            .css_classes(["caption"])
            .build();
        if !item.unread {
            preview.add_css_class("dimmed");
        }
        let bottom = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        bottom.append(&preview);
        if item.muted {
            bottom.append(
                &gtk::Image::builder()
                    .icon_name("notifications-disabled-symbolic")
                    .tooltip_text(pgettext("muted chat", "Muted"))
                    .css_classes(["dimmed"])
                    .pixel_size(12)
                    .build(),
            );
        }
        if item.unread {
            bottom.append(
                &gtk::Box::builder()
                    .css_classes(["unread-dot"])
                    .valign(gtk::Align::Center)
                    .build(),
            );
        }
        let text = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(2)
            .valign(gtk::Align::Center)
            .hexpand(true)
            .build();
        text.append(&top);
        text.append(&bottom);
        let content = gtk::Box::builder()
            .spacing(12)
            .margin_top(6)
            .margin_bottom(6)
            .build();
        content.append(&avatar);
        content.append(&text);
        row.set_child(Some(&content));
        row.upcast()
    }

    /// The menu of a chat: by a right click, a long press, Menu or Shift+F10 on its row. It hangs
    /// on the page and not on the row, which goes when the list changes under the open menu.
    fn add_chat_menu(self: &Rc<Self>, page: &gtk::Box) {
        let group = gio::SimpleActionGroup::new();
        for (name, change) in RowChange::ACTIONS {
            let action = gio::SimpleAction::new(name, Some(glib::VariantTy::STRING));
            let weak = Rc::downgrade(self);
            action.connect_activate(move |_, id| {
                if let (Some(sidebar), Some(chat_id)) =
                    (weak.upgrade(), id.and_then(|id| id.get::<String>()))
                {
                    sidebar.change_chat(chat_id, change);
                }
            });
            group.add_action(&action);
        }
        page.insert_action_group("chat", Some(&group));
        let click = gtk::GestureClick::builder()
            .button(gdk::BUTTON_SECONDARY)
            .build();
        let (weak, parent) = (Rc::downgrade(self), page.downgrade());
        click.connect_pressed(move |gesture, _, x, y| {
            if let (Some(sidebar), Some(page)) = (weak.upgrade(), parent.upgrade())
                && let Some(row) = sidebar.chat_list.row_at_y(y as i32)
                && sidebar.open_chat_menu(&page, &row, Some((x, y)))
            {
                gesture.set_state(gtk::EventSequenceState::Claimed);
            }
        });
        self.chat_list.add_controller(click);

        let press = gtk::GestureLongPress::builder().touch_only(true).build();
        let (weak, parent) = (Rc::downgrade(self), page.downgrade());
        press.connect_pressed(move |gesture, x, y| {
            if let (Some(sidebar), Some(page)) = (weak.upgrade(), parent.upgrade())
                && let Some(row) = sidebar.chat_list.row_at_y(y as i32)
                && sidebar.open_chat_menu(&page, &row, Some((x, y)))
            {
                gesture.set_state(gtk::EventSequenceState::Claimed);
            }
        });
        self.chat_list.add_controller(press);

        let (weak, parent) = (Rc::downgrade(self), page.downgrade());
        let open = gtk::CallbackAction::new(move |_, _| {
            let opened = weak
                .upgrade()
                .zip(parent.upgrade())
                .is_some_and(|(sidebar, page)| {
                    let row = sidebar.chat_list.focus_child();
                    row.and_downcast::<gtk::ListBoxRow>()
                        .is_some_and(|row| sidebar.open_chat_menu(&page, &row, None))
                });
            if opened {
                glib::Propagation::Stop
            } else {
                glib::Propagation::Proceed
            }
        });
        let keys = gtk::ShortcutController::new();
        keys.add_shortcut(gtk::Shortcut::new(
            gtk::ShortcutTrigger::parse_string("Menu|<Shift>F10"),
            Some(open),
        ));
        self.chat_list.add_controller(keys);
    }

    fn change_chat(self: &Rc<Self>, chat_id: String, change: RowChange) {
        let context = &self.context;
        // Asked now: once hidden, the chat is no longer in the cache or the list.
        let hidden = (change == RowChange::Hidden)
            .then(|| context.backend.store.chat(&chat_id).ok().flatten())
            .flatten();
        let next = self.chat_after(&chat_id);
        match change {
            // From now on, or seeing the open chat would mark it as read again.
            RowChange::Unread(true) => context.keep_unread(&chat_id),
            RowChange::Unread(false) => context.stop_keeping_unread(&chat_id),
            _ => {}
        }
        *self.changing.borrow_mut() = Some((chat_id.clone(), change));
        let (done, changed) = async_channel::bounded(1);
        context.backend.send(change.command(chat_id.clone(), done));
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let changed = changed.recv().await.is_ok();
            let Some(sidebar) = weak.upgrade() else {
                return;
            };
            if changed {
                // Clicked or written in before Teams had the mark: it is read after all.
                if change == RowChange::Unread(true) && !sidebar.context.keeps_unread(&chat_id) {
                    sidebar.context.backend.send(Command::MarkRead(chat_id));
                }
                if let (Some(chat), Some(handler)) = (hidden, &*sidebar.on_hidden.borrow()) {
                    handler(chat, next.as_deref());
                }
                return;
            }
            // Not done: its row stays as it is, and the focus follows nothing.
            if change == RowChange::Unread(true) {
                sidebar.context.stop_keeping_unread(&chat_id);
            }
            sidebar
                .changing
                .borrow_mut()
                .take_if(|changing| *changing == (chat_id, change));
        });
    }

    /// Opens the menu of the chat in `row`: at a point of the list, or below the row.
    fn open_chat_menu(
        self: &Rc<Self>,
        page: &gtk::Box,
        row: &gtk::ListBoxRow,
        at: Option<(f64, f64)>,
    ) -> bool {
        let Some(item) = self.chat_at(row.index()) else {
            return false;
        };
        // Still open, it gives the focus back first.
        let last = self.chat_menu.take();
        if let Some(last) = last {
            last.popdown();
            last.unparent();
        }
        let place = match at {
            Some((x, y)) => self
                .chat_list
                .compute_point(page, &graphene::Point::new(x as f32, y as f32))
                .map(|point| gdk::Rectangle::new(point.x() as i32, point.y() as i32, 1, 1)),
            None => row.compute_bounds(page).map(|bounds| {
                gdk::Rectangle::new(
                    bounds.x() as i32,
                    bounds.y() as i32,
                    bounds.width() as i32,
                    bounds.height() as i32,
                )
            }),
        };
        let from = self.focused_chat().map(MenuFrom::Chat).or_else(|| {
            let focus = self.chat_list.root()?.focus()?;
            Some(MenuFrom::Widget(focus.downgrade()))
        });
        self.menu_from.replace(from);
        let model = gio::Menu::new();
        for group in chat_menu_entries(&item) {
            let section = gio::Menu::new();
            for (label, action) in group {
                let entry = gio::MenuItem::new(Some(&label), None);
                entry.set_action_and_target_value(Some(action), Some(&item.id.to_variant()));
                section.append_item(&entry);
            }
            model.append_section(None, &section);
        }
        // A new one each time: with other entries, GTK measures an old one too low for them.
        let menu = gtk::PopoverMenu::from_model(Some(&model));
        menu.set_has_arrow(false);
        menu.set_halign(gtk::Align::Start);
        menu.set_parent(page);
        let weak = Rc::downgrade(self);
        menu.connect_closed(move |_| {
            if let Some(sidebar) = weak.upgrade()
                && let Some(from) = sidebar.menu_from.take()
            {
                match from {
                    MenuFrom::Chat(id) => sidebar.focus_chat(&id),
                    // Not `grab_focus`, which selects all the text of an entry.
                    MenuFrom::Widget(widget) => {
                        if let (Some(widget), Some(root)) =
                            (widget.upgrade(), sidebar.chat_list.root())
                        {
                            root.set_focus(Some(&widget));
                        }
                    }
                }
            }
        });
        menu.set_pointing_to(place.as_ref());
        menu.popup();
        self.chat_menu.replace(Some(menu));
        true
    }

    fn chat_at(&self, index: i32) -> Option<ChatItem> {
        let object = self.chat_filtered.item(u32::try_from(index).ok()?)?;
        let boxed = object.downcast::<glib::BoxedAnyObject>().ok()?;
        let item = boxed.borrow::<ChatItem>().clone();
        Some(item)
    }

    fn chat_selected(&self, index: i32, activated: bool) {
        if self.suppress.get() {
            return;
        }
        let Some(item) = self.chat_at(index) else {
            return;
        };
        self.suppress.set(true);
        self.team_list.unselect_all();
        self.suppress.set(false);
        self.open(
            Target {
                id: item.id,
                title: item.title,
                subtitle: item.subtitle,
                channel: false,
                thread_root: None,
            },
            activated,
        );
    }

    fn team_row_activated(&self, index: i32) {
        let row = usize::try_from(index)
            .ok()
            .and_then(|index| self.team_rows.borrow().get(index).cloned());
        match row {
            Some(TeamRow::Team(id)) => {
                {
                    let mut expanded = self.expanded.borrow_mut();
                    if !expanded.remove(&id) {
                        expanded.insert(id);
                    }
                }
                self.rebuild_teams();
            }
            Some(TeamRow::Channel(target)) => {
                self.suppress.set(true);
                self.chat_list.unselect_all();
                self.suppress.set(false);
                self.open(target, true);
            }
            None => {}
        }
    }

    /// Reads the sidebar from the cache and updates both lists.
    /// The dot's colour and shape, and the words for it in the row's description.
    fn paint_dot(&self, presence: &PresenceDot) {
        let (Some(dot), Some(row)) = (presence.dot.upgrade(), presence.row.upgrade()) else {
            return;
        };
        let seen = self.presence.borrow().get(&presence.user_id).copied();
        let seen = seen.filter(|seen| seen.badge);
        if let Some(seen) = seen {
            super::status::show(&dot, seen.shown);
            dot.set_tooltip_text(Some(&presence_text(seen.label)));
        }
        dot.set_visible(seen.is_some());
        let label = seen.map(|seen| seen.label);
        describe(&row, &spoken_signs(presence.signs, label));
    }

    /// Someone's presence changed: repaints the dots.
    pub fn presence_changed(&self) {
        let users: Vec<String> = self
            .chat_items
            .borrow()
            .iter()
            .filter_map(|item| item.presence_user.clone())
            .collect();
        *self.presence.borrow_mut() = self.context.backend.presences(&users);
        self.dots
            .borrow_mut()
            .retain(|presence| presence.dot.upgrade().is_some());
        for presence in self.dots.borrow().iter() {
            self.paint_dot(presence);
        }
    }

    pub fn refresh(self: &Rc<Self>) {
        // Before the cache read, so a failed read leaves no spinner behind.
        if self.sync_older() {
            self.ask_if_end_shows();
        }
        let data = match self.context.backend.store.sidebar() {
            Ok(data) => data,
            Err(error) => {
                log::warn!("sidebar not read from the cache: {error}");
                return;
            }
        };
        let me = self.context.me();
        let items: Vec<ChatItem> = data
            .chats
            .iter()
            .map(|chat| chat_item(chat, me.as_deref()))
            .collect();
        let favorites = pins::favorites(&self.context.backend.store).unwrap_or_else(|error| {
            log::warn!("pinned chats not read from the cache: {error}");
            None
        });
        let items = pinned_first(items, favorites.as_ref());
        let users: Vec<String> = items
            .iter()
            .filter_map(|item| item.presence_user.clone())
            .collect();
        let new: Vec<String> = users
            .iter()
            .filter(|user_id| self.watched.borrow_mut().insert((*user_id).clone()))
            .cloned()
            .collect();
        if !new.is_empty() {
            self.context
                .backend
                .send(crate::backend::Command::WatchPresence(new));
        }
        *self.presence.borrow_mut() = self.context.backend.presences(&users);
        self.suppress.set(true);
        let focused = self.focused_chat();
        let after = focused.as_ref().and_then(|id| self.chat_after(id));
        splice_diff(&self.chat_model, &mut self.chat_items.borrow_mut(), items);
        self.suppress.set(false);
        self.reselect_chat();
        self.follow_changed(focused.as_deref(), after.as_deref());
        let store = &self.context.backend.store;
        let teams = team_items(&data, |team| store.team_thread_id(team).ok().flatten());
        if *self.teams.borrow() != teams {
            if self.teams.borrow().is_empty() {
                // First load: open every team, as Teams does for a short list.
                self.expanded
                    .borrow_mut()
                    .extend(teams.iter().take(5).map(|team| team.id.clone()));
            }
            *self.teams.borrow_mut() = teams;
            self.rebuild_teams();
        }
    }

    /// The spinner under the list follows the engine. True when the end, still near, should ask
    /// again (`older_chats_ask_again`).
    fn sync_older(&self) -> bool {
        let older = self.context.backend.older_chats();
        let previous = self.older.replace(older);
        self.older_row.set_visible(older.1);
        older_chats_ask_again(previous, older)
    }

    /// The end of the chat list is near: Teams' next page of older chats, if it has one and none
    /// loads. Once the page is in, the end asks again if it is still near.
    fn request_older_chats(self: &Rc<Self>) {
        if self.older_asked.get() || !wants_older_chats(self.context.backend.older_chats()) {
            return;
        }
        self.older_asked.set(true);
        let (done, loaded) = async_channel::bounded(1);
        self.context
            .backend
            .send(crate::backend::Command::LoadOlderChats { done });
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            // Dropped unanswered when no account is connected: nothing to ask again then.
            let answered = loaded.recv().await.is_ok();
            if let Some(sidebar) = weak.upgrade() {
                sidebar.older_asked.set(false);
                sidebar.sync_older();
                if answered {
                    sidebar.ask_if_end_shows();
                }
            }
        });
    }

    /// Asks for older chats if the end of the list is near once the rows just changed are laid
    /// out: in the second frame from now, as a frame lays out after its tick callbacks. Waits
    /// while the list is not shown, one check at a time: asking while one waits makes it count
    /// its frames again.
    fn ask_if_end_shows(self: &Rc<Self>) {
        if self.marking_all.get() || self.end_check.replace(Some(0)).is_some() {
            return;
        }
        let weak = Rc::downgrade(self);
        self.chat_scroller.add_tick_callback(move |scroller, _| {
            let Some(sidebar) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let frames = sidebar.end_check.get().unwrap_or_default() + 1;
            if frames < 2 {
                sidebar.end_check.set(Some(frames));
                return glib::ControlFlow::Continue;
            }
            sidebar.end_check.set(None);
            let adjustment = scroller.vadjustment();
            if near_end(
                adjustment.value(),
                adjustment.upper(),
                adjustment.page_size(),
            ) {
                sidebar.request_older_chats();
            }
            glib::ControlFlow::Break
        });
    }

    /// Mark All as Read starts or ends. The list reloads only when it ends, so a page of older
    /// chats that comes meanwhile would leave the end near and ask for the next one, page after
    /// page: the end checks once, after the reload at its end.
    pub fn set_marking_all(self: &Rc<Self>, running: bool) {
        self.marking_all.set(running);
        if !running {
            self.refresh();
            self.ask_if_end_shows();
        }
    }

    /// Builds every row again, e.g. after new pictures arrived (the row data is unchanged).
    pub fn redraw(self: &Rc<Self>) {
        self.suppress.set(true);
        self.chat_model.remove_all();
        self.chat_items.borrow_mut().clear();
        self.suppress.set(false);
        self.refresh();
        self.rebuild_teams();
    }

    pub fn is_empty(&self) -> bool {
        self.chat_items.borrow().is_empty() && self.teams.borrow().is_empty()
    }

    fn row_of(&self, id: &str) -> Option<gtk::ListBoxRow> {
        let index = (0..self.chat_filtered.n_items() as i32)
            .find(|index| self.chat_at(*index).is_some_and(|item| item.id == id))?;
        self.chat_list.row_at_index(index)
    }

    /// The chat whose row has the keyboard focus.
    fn focused_chat(&self) -> Option<String> {
        let focus = self.chat_list.root()?.focus()?;
        let row = focus.downcast::<gtk::ListBoxRow>().ok()?;
        if !row.is_ancestor(&self.chat_list) {
            return None;
        }
        Some(self.chat_at(row.index())?.id)
    }

    /// Puts the keyboard focus on a chat's row without opening the chat.
    fn focus_chat(&self, id: &str) {
        if let Some(row) = self.row_of(id) {
            self.suppress.set(true);
            row.grab_focus();
            self.suppress.set(false);
        }
    }

    /// The row just changed from its menu was made again, perhaps in another place: the focus it
    /// had goes there, or to the row `after` it when the chat is hidden. Only then: following a
    /// chat at every change would scroll the list on its own.
    fn follow_changed(&self, focused: Option<&str>, after: Option<&str>) {
        let Some((id, change)) = self.changing.borrow().clone() else {
            return;
        };
        let item = self
            .chat_items
            .borrow()
            .iter()
            .find(|item| item.id == id)
            .cloned();
        let goes_to = match item {
            Some(_) => Some(id.as_str()),
            None => after,
        };
        if focused == Some(id.as_str())
            && self.focused_chat().as_deref() != goes_to
            && let Some(goes_to) = goes_to
        {
            self.focus_chat(goes_to);
        }
        if change.shows(item.as_ref()) {
            self.changing.replace(None);
        }
    }

    /// Selects the row of the open conversation again after the list changed under it.
    fn reselect_chat(&self) {
        let selected = self.selected.borrow().clone();
        self.suppress.set(true);
        match selected.and_then(|id| self.row_of(&id)) {
            Some(row) => self.chat_list.select_row(Some(&row)),
            None => self.chat_list.unselect_all(),
        }
        self.suppress.set(false);
    }

    fn rebuild_teams(&self) {
        let query = self.query.borrow().clone();
        let selected = self.selected.borrow().clone();
        self.suppress.set(true);
        while let Some(child) = self.team_list.first_child() {
            self.team_list.remove(&child);
        }
        let mut rows = Vec::new();
        let mut selected_row = None;
        for team in self.teams.borrow().iter() {
            let channels: Vec<&ChannelItem> = team
                .channels
                .iter()
                .filter(|channel| matches(&query, &channel.name) || matches(&query, &team.name))
                .collect();
            if channels.is_empty() && !query.is_empty() {
                continue;
            }
            let expanded = !query.is_empty() || self.expanded.borrow().contains(&team.id);
            let (row, content) = team_header(&team.name, expanded);
            Teams::add_menu(
                &row,
                &content,
                &Teams::team_model(team.menu, &team.id),
                false,
            );
            self.team_list.append(&row);
            rows.push(TeamRow::Team(team.id.clone()));
            if !expanded {
                continue;
            }
            for channel in channels {
                let (row, content) = channel_row(channel);
                let menu = Teams::channel_model(channel.menu, &channel.id);
                Teams::add_menu(&row, &content, &menu, true);
                notifications::install(&self.context, &row, &channel.id);
                self.team_list.append(&row);
                if selected.as_deref() == Some(channel.id.as_str()) {
                    selected_row = Some(row);
                }
                rows.push(TeamRow::Channel(Target {
                    id: channel.id.clone(),
                    title: channel.name.clone(),
                    subtitle: team.name.clone(),
                    channel: true,
                    thread_root: None,
                }));
            }
        }
        *self.team_rows.borrow_mut() = rows;
        if let Some(row) = selected_row {
            self.team_list.select_row(Some(&row));
        }
        self.suppress.set(false);
    }

    /// Whether [`Self::select`] finds the conversation, and if it is a channel; selects nothing.
    pub fn lists(&self, id: &str) -> Option<bool> {
        let store = &self.context.backend.store;
        if self.chat_items.borrow().iter().any(|item| item.id == id) {
            Some(false)
        } else if self
            .teams
            .borrow()
            .iter()
            .any(|team| team.channels.iter().any(|channel| channel.id == id))
            || store.channel(id).ok().flatten().is_some()
        {
            Some(true)
        } else {
            store.chat(id).ok().flatten().map(|_| false)
        }
    }

    /// The title and the line under it of a chat as the list has them now.
    pub fn chat_titles(&self, id: &str) -> Option<(String, String)> {
        let items = self.chat_items.borrow();
        if let Some(item) = items.iter().find(|item| item.id == id) {
            return Some((item.title.clone(), item.subtitle.clone()));
        }
        // Opened from a notification or a link before the list has it.
        let chat = self.context.backend.store.chat(id).ok().flatten()?;
        let item = chat_item(&chat, self.context.me().as_deref());
        Some((item.title, item.subtitle))
    }

    /// Whether the Chat page is the one shown.
    pub fn shows_chats(&self) -> bool {
        self.stack.visible_child_name().as_deref() == Some("chat")
    }

    /// The chat that takes the place of this one when it goes: the next in the list, or the one
    /// before the last.
    pub fn chat_after(&self, id: &str) -> Option<String> {
        let items = self.chat_items.borrow();
        let at = items.iter().position(|item| item.id == id)?;
        let next = items
            .get(at + 1)
            .or_else(|| items.get(at.checked_sub(1)?))?;
        Some(next.id.clone())
    }

    /// Shows a conversation by id (from a notification), switching between Chat and Teams.
    pub fn select(&self, id: &str) -> Option<Target> {
        if let Some(item) = self.chat_items.borrow().iter().find(|item| item.id == id) {
            self.stack.set_visible_child_name("chat");
            return Some(Target {
                id: item.id.clone(),
                title: item.title.clone(),
                subtitle: item.subtitle.clone(),
                channel: false,
                thread_root: None,
            });
        }
        let teams = self.teams.borrow();
        let Some((team, channel)) = teams.iter().find_map(|team| {
            team.channels
                .iter()
                .find(|channel| channel.id == id)
                .map(|channel| (team, channel))
        }) else {
            return self.select_cached(id);
        };
        self.stack.set_visible_child_name("teams");
        self.expanded.borrow_mut().insert(team.id.clone());
        Some(Target {
            id: channel.id.clone(),
            title: channel.name.clone(),
            subtitle: team.name.clone(),
            channel: true,
            thread_root: None,
        })
    }

    /// A conversation the cache has but the list does not show yet (a notification of a chat
    /// that came before the next sync): opened all the same, as Rusty Teams'
    /// `selection_for_or_store` (fe6d4bb8).
    fn select_cached(&self, id: &str) -> Option<Target> {
        let store = &self.context.backend.store;
        if let Some(channel) = store.channel(id).ok().flatten() {
            let team = store.team(&channel.team_id).ok().flatten();
            return Some(Target {
                id: channel.id,
                title: channel.name,
                subtitle: team.map(|team| team.name).unwrap_or_default(),
                channel: true,
                thread_root: None,
            });
        }
        let chat = store.chat(id).ok().flatten()?;
        let item = chat_item(&chat, self.context.me().as_deref());
        Some(Target {
            id: item.id,
            title: item.title,
            subtitle: item.subtitle,
            channel: false,
            thread_root: None,
        })
    }

    /// Marks the conversation as the open one and highlights its row.
    pub fn mark_open(&self, target: &Target) {
        *self.selected.borrow_mut() = Some(target.id.clone());
        if target.channel {
            self.suppress.set(true);
            self.chat_list.unselect_all();
            self.suppress.set(false);
            self.rebuild_teams();
        } else {
            self.suppress.set(true);
            self.team_list.unselect_all();
            self.suppress.set(false);
            self.reselect_chat();
        }
    }
}

fn team_header(name: &str, expanded: bool) -> (gtk::ListBoxRow, gtk::Box) {
    let avatar = adw::Avatar::new(28, Some(name), true);
    let label = gtk::Label::builder()
        .label(name)
        .xalign(0.0)
        .hexpand(true)
        .ellipsize(pango::EllipsizeMode::End)
        .build();
    let arrow = gtk::Image::from_icon_name(if expanded {
        "pan-down-symbolic"
    } else {
        "pan-end-symbolic"
    });
    let content = gtk::Box::builder()
        .spacing(12)
        .margin_top(4)
        .margin_bottom(4)
        .build();
    content.append(&avatar);
    content.append(&label);
    content.append(&arrow);
    let row = gtk::ListBoxRow::builder()
        .child(&content)
        .selectable(false)
        .build();
    row.update_state(&[gtk::accessible::State::Expanded(Some(expanded))]);
    (row, content)
}

fn channel_row(channel: &ChannelItem) -> (gtk::ListBoxRow, gtk::Box) {
    let label = gtk::Label::builder()
        .label(&channel.name)
        .xalign(0.0)
        .hexpand(true)
        .ellipsize(pango::EllipsizeMode::End)
        // Under the team's name: its avatar (28) and the gap (12).
        .margin_start(40)
        .build();
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    content.append(&label);
    let row = gtk::ListBoxRow::builder().child(&content).build();
    if channel.unread {
        label.add_css_class("heading");
        let signs = Signs {
            unread: true,
            ..Signs::default()
        };
        describe(&row, &spoken_signs(signs, None));
    }
    (row, content)
}

/// A search snippet with its matched words in bold.
fn snippet_markup(snippet: &str) -> String {
    let mut markup = String::new();
    let mut rest = snippet;
    while let Some(start) = rest.find(store::HIGHLIGHT_START) {
        markup.push_str(&glib::markup_escape_text(&rest[..start]));
        rest = &rest[start + store::HIGHLIGHT_START.len_utf8()..];
        let end = rest.find(store::HIGHLIGHT_END).unwrap_or(rest.len());
        markup.push_str("<b>");
        markup.push_str(&glib::markup_escape_text(&rest[..end]));
        markup.push_str("</b>");
        rest = rest
            .get(end + store::HIGHLIGHT_END.len_utf8()..)
            .unwrap_or_default();
    }
    markup.push_str(&glib::markup_escape_text(rest));
    crate::format::one_line(&markup).replace("...", "\u{2026}")
}

#[cfg(test)]
mod mark_all_tests {
    use super::{
        ChatItem, RowChange, Signs, chat_item, chat_menu_entries, pinned_first, section_title,
    };
    use super::{spoken_signs, to_mark_read};

    #[test]
    fn the_chat_with_yourself_shows_your_picture() {
        let mut chat = store::ChatRecord {
            id: teams_core::NOTES_CHAT_ID.to_owned(),
            kind: "oneOnOne".to_owned(),
            title: "Sam Sample (You)".to_owned(),
            ..store::ChatRecord::default()
        };
        let shown = |chat: &store::ChatRecord| chat_item(chat, Some("me")).avatar_user;
        assert_eq!(shown(&chat).as_deref(), Some("me"));
        chat.id = "19:other@unq.gbl.spaces".to_owned();
        assert_eq!(shown(&chat), None);
    }

    #[test]
    fn screen_readers_hear_the_signs_of_a_chat() {
        let signs = |pinned, unread, muted| Signs {
            pinned,
            unread,
            muted,
        };
        assert_eq!(spoken_signs(Signs::default(), None), "");
        assert_eq!(
            spoken_signs(signs(true, true, true), Some("Away")),
            "Pinned, Unread, Muted, Away"
        );
        // Teams reported a presence the app has no words for.
        assert_eq!(spoken_signs(signs(false, true, false), Some("")), "Unread");
    }

    fn chat(id: &str, unread: bool, muted: bool) -> ChatItem {
        ChatItem {
            id: id.to_owned(),
            title: id.to_owned(),
            subtitle: String::new(),
            preview: String::new(),
            time: String::new(),
            unread,
            muted,
            pinned: false,
            meeting: false,
            avatar_user: None,
            presence_user: None,
        }
    }

    #[test]
    fn pinned_chats_come_first_in_teams_order_or_newest_first() {
        let newest_first = || {
            ["a", "b", "c", "d"]
                .map(|id| chat(id, false, false))
                .to_vec()
        };
        let shown = |folder: Option<&store::FolderRecord>| -> Vec<(String, bool)> {
            pinned_first(newest_first(), folder)
                .into_iter()
                .map(|chat| (chat.id, chat.pinned))
                .collect()
        };
        let listed = |chats: [(&str, bool); 4]| chats.map(|(id, on)| (id.to_owned(), on)).to_vec();
        let unpinned = listed([("a", false), ("b", false), ("c", false), ("d", false)]);
        assert_eq!(shown(None), unpinned);
        let mut folder = store::FolderRecord {
            id: "favorites".to_owned(),
            name: "Favorites".to_owned(),
            kind: "Favorites".to_owned(),
            expanded: true,
            sort_type: None,
            unread_only: false,
            // "gone" is not in the cache, or is a channel.
            conversation_ids: ["d", "gone", "b"].map(str::to_owned).to_vec(),
            emoji: None,
        };
        assert_eq!(
            shown(Some(&folder)),
            listed([("d", true), ("b", true), ("a", false), ("c", false)])
        );
        folder.sort_type = Some("MostRecent".to_owned());
        assert_eq!(
            shown(Some(&folder)),
            listed([("b", true), ("d", true), ("a", false), ("c", false)])
        );
        folder.conversation_ids.clear();
        assert_eq!(shown(Some(&folder)), unpinned);
    }

    #[test]
    fn a_chats_menu_offers_what_it_is_not() {
        let actions = |item: &ChatItem| {
            let [first, last] = chat_menu_entries(item);
            let names = first.into_iter().chain(last).map(|(_, action)| action);
            names.collect::<Vec<_>>()
        };
        let mut item = chat("a", false, false);
        item.time = "10:00".to_owned();
        assert_eq!(
            actions(&item),
            ["chat.unread", "chat.pin", "chat.mute", "chat.hide"]
        );
        (item.unread, item.muted, item.pinned) = (true, true, true);
        assert_eq!(
            actions(&item),
            ["chat.read", "chat.unpin", "chat.unmute", "chat.hide"]
        );
        // Your own notes, still empty.
        let notes = chat("48:notes", false, false);
        assert_eq!(actions(&notes), ["chat.pin", "chat.hide"]);
    }

    #[test]
    fn a_change_is_waited_for_until_the_list_shows_it() {
        let item = chat("a", true, false);
        assert!(RowChange::Unread(true).shows(Some(&item)));
        assert!(!RowChange::Muted(true).shows(Some(&item)));
        assert!(!RowChange::Hidden.shows(Some(&item)));
        // Hidden here or gone by itself: nothing to wait for.
        assert!(RowChange::Hidden.shows(None) && RowChange::Pinned(true).shows(None));
    }

    #[test]
    fn the_list_has_titles_only_with_a_pinned_chat() {
        assert_eq!(section_title(true, None).as_deref(), Some("Pinned"));
        assert_eq!(section_title(true, Some(true)), None);
        assert_eq!(section_title(false, Some(true)).as_deref(), Some("Chats"));
        assert_eq!(section_title(false, Some(false)), None);
        assert_eq!(section_title(false, None), None);
    }

    #[test]
    fn mark_all_as_read_marks_the_unread_chats_or_every_channel() {
        let chats = [
            chat("read", false, false),
            chat("new", true, false),
            chat("quiet", true, true),
        ];
        assert_eq!(
            to_mark_read("chat", &chats),
            Some((vec!["new".to_owned(), "quiet".to_owned()], false))
        );
        assert_eq!(to_mark_read("chat", &chats[..1]), None);
        // Teams marks the channels itself, unread here or not.
        assert_eq!(to_mark_read("teams", &[]), Some((Vec::new(), true)));
        assert_eq!(to_mark_read("activity", &chats), None);
        assert_eq!(to_mark_read("calendar", &chats), None);
    }
}

#[cfg(test)]
mod older_chats_tests {
    use super::{near_end, older_chats_ask_again, wants_older_chats};

    #[test]
    fn older_chats_load_only_while_teams_has_more_and_none_load() {
        assert!(wants_older_chats((true, false)));
        assert!(!wants_older_chats((true, true)));
        assert!(!wants_older_chats((false, false)));
        assert!(!wants_older_chats((false, true)));
    }

    #[test]
    fn the_end_in_view_asks_again_after_a_page_or_when_teams_lists_more() {
        assert!(older_chats_ask_again((true, true), (true, false)));
        assert!(older_chats_ask_again((true, true), (false, false)));
        assert!(older_chats_ask_again((false, false), (true, false)));
        assert!(!older_chats_ask_again((true, false), (true, false)));
        assert!(!older_chats_ask_again((true, false), (true, true)));
        assert!(!older_chats_ask_again((false, false), (false, false)));
    }

    #[test]
    fn the_end_is_near_within_a_screen_or_when_the_list_fits() {
        // 2000 px of rows in a 400 px view: the end is a screen below from 1200 px down.
        assert!(near_end(1600.0, 2000.0, 400.0));
        assert!(near_end(1200.0, 2000.0, 400.0));
        assert!(near_end(1199.5, 2000.0, 400.0));
        assert!(!near_end(1100.0, 2000.0, 400.0));
        // A short list needs no scrolling.
        assert!(near_end(0.0, 300.0, 400.0));
        // Not laid out yet.
        assert!(!near_end(0.0, 0.0, 0.0));
    }
}

#[cfg(test)]
mod snippet_tests {
    use super::snippet_markup;

    #[test]
    fn found_words_are_bold_and_the_rest_is_escaped() {
        let snippet = format!(
            "a <tag> & {}plan{} b",
            store::HIGHLIGHT_START,
            store::HIGHLIGHT_END
        );
        assert_eq!(
            snippet_markup(&snippet),
            "a &lt;tag&gt; &amp; <b>plan</b> b"
        );
    }
}
