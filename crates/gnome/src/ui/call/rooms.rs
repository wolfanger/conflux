//! Breakout rooms for the organizer of a meeting, after Rusty Teams' `breakout_board.rs` and
//! `call_breakout.rs`: create, fill, open and close them.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::hash::{BuildHasher as _, RandomState};
use std::rc::{Rc, Weak};

use adw::prelude::*;
use calling::{
    BreakoutRoom, CallCommand, MeetingRooms, MeetingTarget, RoomPerson, RoomSettings, RoomsRequest,
};
use gtk::{gio, glib, pango};

use super::window::CallWindow;
use crate::i18n::{gettext, tr, trn};

const MOST_ROOMS: usize = calling::breakout_rooms::MOST_ROOMS;
/// Minutes, as Rusty Teams offers them.
const LIMITS: [u32; 9] = [5, 10, 15, 20, 30, 45, 60, 90, 120];
const DEFAULT_LIMIT: u32 = 30;

/// The rooms as last read, and the one request that may be on its way.
#[derive(Debug, Default)]
struct Board {
    loaded: Option<MeetingRooms>,
    running: Option<RoomsRequest>,
    failed: bool,
    /// Threads of the open rooms. The list of the service calls an open room without people closed.
    open: Option<Vec<String>>,
}

impl Board {
    /// False while another request is on its way.
    fn start(&mut self, request: &RoomsRequest) -> bool {
        if self.running.is_some() {
            return false;
        }
        self.running = Some(request.clone());
        self.failed = false;
        true
    }

    fn settle(&mut self, result: Result<MeetingRooms, String>) {
        let request = self.running.take();
        let rooms = match result {
            Ok(rooms) => rooms,
            Err(error) => {
                log::warn!("breakout rooms: {error}");
                self.failed = true;
                if request == Some(RoomsRequest::Load) {
                    // Not known to be so any more: Try Again instead of old rooms.
                    self.loaded = None;
                }
                return;
            }
        };
        match request {
            Some(RoomsRequest::Open(opened)) => {
                let mut open = self.open_threads(&rooms);
                open.extend(opened.into_iter().map(|room| room.thread_id));
                self.open = Some(open);
            }
            Some(RoomsRequest::Close(closed)) => {
                let mut open = self.open_threads(&rooms);
                open.retain(|thread| closed.iter().all(|room| room.thread_id != *thread));
                self.open = Some(open);
            }
            Some(RoomsRequest::DeleteAll) => self.open = None,
            _ => {}
        }
        self.loaded = Some(rooms);
    }

    fn open_threads(&self, rooms: &MeetingRooms) -> Vec<String> {
        self.open.clone().unwrap_or_else(|| {
            let open = rooms.rooms.iter().filter(|room| room.open);
            open.map(|room| room.target.thread_id.clone()).collect()
        })
    }

    fn is_open(&self, room: &BreakoutRoom) -> bool {
        match &self.open {
            Some(open) => open.contains(&room.target.thread_id),
            None => room.open,
        }
    }

    fn rooms(&self) -> &[BreakoutRoom] {
        self.loaded.as_ref().map_or(&[], |loaded| &loaded.rooms)
    }

    fn room(&self, thread: &str) -> Option<&BreakoutRoom> {
        let mut rooms = self.rooms().iter();
        rooms.find(|room| room.target.thread_id == thread)
    }

    fn any_open(&self) -> bool {
        self.rooms().iter().any(|room| self.is_open(room))
    }

    /// The meetings of the rooms that are open, or of those that are not.
    fn targets(&self, open: bool) -> Vec<MeetingTarget> {
        let rooms = self.rooms().iter();
        rooms
            .filter(|room| self.is_open(room) == open)
            .map(|room| room.target.clone())
            .collect()
    }

    fn is_assigned(&self, mri: &str) -> bool {
        let mut rooms = self.rooms().iter();
        rooms.any(|room| room.people.iter().any(|person| person.mri == mri))
    }

    /// The rooms that change when a person goes to the room with this thread, or to none.
    fn moved(&self, mri: &str, to: Option<&str>) -> Vec<BreakoutRoom> {
        let known = self
            .rooms()
            .iter()
            .flat_map(|room| &room.people)
            .find(|person| person.mri == mri);
        let person = known.cloned().unwrap_or_else(|| room_person(mri));
        let mut changed = Vec::new();
        for room in self.rooms() {
            let inside = room.people.iter().any(|other| other.mri == mri);
            let wanted = to == Some(room.target.thread_id.as_str());
            if inside == wanted {
                continue;
            }
            let mut room = room.clone();
            if wanted {
                room.people.push(person.clone());
            } else {
                room.people.retain(|other| other.mri != mri);
            }
            changed.push(room);
        }
        changed
    }

    /// Deals `people` out again. Whoever is not among them stays: they are in their open room, not
    /// in the main meeting.
    fn shuffled(&self, people: Vec<RoomPerson>) -> Vec<BreakoutRoom> {
        let here: Vec<String> = people.iter().map(|person| person.mri.clone()).collect();
        let groups = random_groups(people, self.rooms().len());
        let rooms = self.rooms().iter().cloned().zip(groups);
        rooms
            .map(|(mut room, people)| {
                room.people.retain(|person| !here.contains(&person.mri));
                room.people.extend(people);
                room
            })
            .collect()
    }
}

fn room_person(mri: &str) -> RoomPerson {
    RoomPerson {
        mri: mri.to_owned(),
        upn: None,
    }
}

fn random_groups(mut people: Vec<RoomPerson>, rooms: usize) -> Vec<Vec<RoomPerson>> {
    let order = RandomState::new();
    people.sort_by_key(|person| order.hash_one(&person.mri));
    let mut groups = vec![Vec::new(); rooms];
    for (index, person) in people.into_iter().enumerate() {
        if let Some(group) = groups.get_mut(index % rooms.max(1)) {
            group.push(person);
        }
    }
    groups
}

fn automatic_label(people: usize, rooms: usize) -> String {
    let rooms = rooms.max(1);
    let (fewest, most) = (people / rooms, people.div_ceil(rooms));
    if fewest == most {
        return trn!(
            "Automatically assign {count} person to each room",
            "Automatically assign {count} people to each room",
            fewest,
            count = fewest,
        );
    }
    tr!(
        "Automatically assign {min}–{max} people to each room",
        min = fewest,
        max = most,
    )
}

/// The rooms' names are sent to Teams: everybody in the meeting sees them.
fn room_name(number: usize) -> String {
    tr!("Room {number}", number = number)
}

fn limit_label(minutes: u32) -> String {
    format!("{}:{:02}", minutes / 60, minutes % 60)
}

type Act = fn(&Rc<Rooms>);
type ActOnRoom = fn(&Rc<Rooms>, &BreakoutRoom);

/// The dialog, as long as it is open.
struct View {
    dialog: adw::Dialog,
    pages: adw::NavigationView,
    toasts: adw::ToastOverlay,
    body: adw::Bin,
    add: gtk::Button,
    more: gtk::MenuButton,
    switch: gtk::Button,
    actions: gio::SimpleActionGroup,
}

/// The organizer's breakout rooms of one meeting.
pub struct Rooms {
    window: Weak<CallWindow>,
    board: RefCell<Board>,
    view: RefCell<Option<View>>,
    /// What the body was built for: building it again would close an open list.
    shown: RefCell<String>,
    /// Names by MRI, also of people who went to a room and so left the main meeting.
    names: RefCell<HashMap<String, String>>,
    count: Cell<usize>,
    automatic: Cell<bool>,
}

impl Rooms {
    pub fn new(window: Weak<CallWindow>) -> Rc<Rooms> {
        Rc::new(Rooms {
            window,
            board: RefCell::default(),
            view: RefCell::default(),
            shown: RefCell::default(),
            names: RefCell::default(),
            count: Cell::new(1),
            automatic: Cell::new(true),
        })
    }

    pub fn open(self: &Rc<Self>) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        if self.view.borrow().is_some() || !window.model().can_manage_rooms() {
            return;
        }
        let view = self.build();
        view.dialog.present(Some(&window.window));
        self.view.replace(Some(view));
        self.shown.borrow_mut().clear();
        // Somebody else may have changed them since.
        self.request(RoomsRequest::Load);
        self.refresh();
    }

    /// The service answered the request on its way.
    pub fn settle(self: &Rc<Self>, result: Result<MeetingRooms, String>) {
        let changed = {
            let mut board = self.board.borrow_mut();
            let changed = board.running.as_ref() != Some(&RoomsRequest::Load);
            board.settle(result);
            changed
        };
        let failed = self.board.borrow().failed;
        if failed && changed {
            self.toast(&gettext("That did not work."));
            // Lists show what was picked. The change itself may have worked, with only the list
            // after it missing, so nothing is tried again before the rooms are read.
            self.shown.borrow_mut().clear();
            self.request(RoomsRequest::Load);
        }
        self.refresh();
    }

    pub fn set_open(self: &Rc<Self>, threads: Vec<String>) {
        self.board.borrow_mut().open = Some(threads);
        self.refresh();
    }

    fn toast(&self, text: &str) {
        if let Some(view) = self.view.borrow().as_ref() {
            let toast = adw::Toast::builder().title(text).use_markup(false).build();
            view.toasts.add_toast(toast);
        }
    }

    fn request(self: &Rc<Self>, request: RoomsRequest) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        if !window.model().can_manage_rooms() || !self.board.borrow_mut().start(&request) {
            return;
        }
        window.send(CallCommand::BreakoutRooms(request));
        self.refresh();
    }

    /// Everybody in the meeting who can be sent to a room, by MRI and name.
    fn people(&self) -> Vec<(String, String)> {
        let window = self.window.upgrade();
        let people = window.map(|window| window.model().assignable());
        let people = people.unwrap_or_default();
        self.names.borrow_mut().extend(people.iter().cloned());
        people
    }

    fn everybody(&self) -> Vec<RoomPerson> {
        let people = self.people();
        people.iter().map(|(mri, _)| room_person(mri)).collect()
    }

    fn build(self: &Rc<Self>) -> View {
        let add = gtk::Button::builder()
            .icon_name("list-add-symbolic")
            .tooltip_text(gettext("Add Room"))
            .action_name("rooms.add")
            .build();
        let menu = gio::Menu::new();
        menu.append(
            Some(&gettext("Make an Announcement…")),
            Some("rooms.announce"),
        );
        menu.append(Some(&gettext("Rooms Settings")), Some("rooms.settings"));
        let remove = gio::Menu::new();
        remove.append(Some(&gettext("Remove Rooms…")), Some("rooms.delete-all"));
        menu.append_section(None, &remove);
        let more = gtk::MenuButton::builder()
            .icon_name("view-more-symbolic")
            .tooltip_text(gettext("More"))
            .menu_model(&menu)
            .build();
        let header = adw::HeaderBar::new();
        header.pack_start(&add);
        header.pack_end(&more);
        let body = adw::Bin::new();
        let clamp = adw::Clamp::builder()
            .child(&body)
            .margin_top(12)
            .margin_bottom(24)
            .margin_start(12)
            .margin_end(12)
            .build();
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&clamp)
            .build();
        let switch = gtk::Button::builder()
            .halign(gtk::Align::Center)
            .margin_top(12)
            .margin_bottom(12)
            .css_classes(["pill"])
            .action_name("rooms.switch-all")
            .build();
        let page = adw::ToolbarView::new();
        page.add_top_bar(&header);
        page.set_content(Some(&scroller));
        page.add_bottom_bar(&switch);
        let pages = adw::NavigationView::new();
        pages.add(&adw::NavigationPage::new(&page, &gettext("Breakout Rooms")));
        let toasts = adw::ToastOverlay::new();
        toasts.set_child(Some(&pages));
        let actions = self.actions();
        toasts.insert_action_group("rooms", Some(&actions));
        let dialog = adw::Dialog::builder()
            .title(gettext("Breakout Rooms"))
            .content_width(460)
            .content_height(600)
            .child(&toasts)
            .build();
        let weak = Rc::downgrade(self);
        dialog.connect_closed(move |_| {
            if let Some(this) = weak.upgrade() {
                this.view.borrow_mut().take();
            }
        });
        View {
            dialog,
            pages,
            toasts,
            body,
            add,
            more,
            switch,
            actions,
        }
    }

    fn actions(self: &Rc<Self>) -> gio::SimpleActionGroup {
        let group = gio::SimpleActionGroup::new();
        let plain: [(&str, Act); 6] = [
            ("add", Rooms::add_room),
            ("switch-all", Rooms::switch_all),
            ("shuffle", Rooms::shuffle),
            ("announce", Rooms::announce),
            ("settings", Rooms::show_settings),
            ("delete-all", Rooms::ask_delete_all),
        ];
        for (name, run) in plain {
            let action = gio::SimpleAction::new(name, None);
            let weak = Rc::downgrade(self);
            action.connect_activate(move |_, _| {
                if let Some(this) = weak.upgrade() {
                    run(&this);
                }
            });
            group.add_action(&action);
        }
        // These name a room by its thread.
        let one: [(&str, ActOnRoom); 3] = [
            ("switch", Rooms::switch_room),
            ("rename", Rooms::rename),
            ("delete", Rooms::ask_delete),
        ];
        for (name, run) in one {
            let action = gio::SimpleAction::new(name, Some(glib::VariantTy::STRING));
            let weak = Rc::downgrade(self);
            action.connect_activate(move |_, thread| {
                let thread = thread.and_then(glib::Variant::str);
                if let Some((this, thread)) = weak.upgrade().zip(thread) {
                    let room = this.board.borrow().room(thread).cloned();
                    if let Some(room) = room {
                        run(&this, &room);
                    }
                }
            });
            group.add_action(&action);
        }
        group
    }

    /// Shows what changed: the rooms, who is in the meeting, or your rights in it.
    pub fn refresh(self: &Rc<Self>) {
        let people = self.people();
        let may = self
            .window
            .upgrade()
            .is_some_and(|window| window.model().can_manage_rooms());
        if !may {
            // Taken out first: closing asks for it again.
            let view = self.view.borrow_mut().take();
            if let Some(view) = view {
                view.dialog.force_close();
            }
            return;
        }
        let view = self.view.borrow();
        let Some(view) = view.as_ref() else {
            return;
        };
        let board = self.board.borrow();
        let busy = board.running.is_some();
        let count = board.rooms().len();
        let any_open = board.any_open();
        for (name, enabled) in [
            ("add", !busy && count < MOST_ROOMS),
            ("switch-all", !busy),
            ("shuffle", !busy),
            ("announce", !busy && any_open),
            ("settings", !busy),
            ("delete-all", !busy),
            ("switch", !busy),
            ("rename", !busy),
            ("delete", !busy),
        ] {
            let action = view.actions.lookup_action(name);
            if let Some(action) = action.and_downcast::<gio::SimpleAction>() {
                action.set_enabled(enabled);
            }
        }
        view.add.set_visible(count > 0);
        view.more.set_visible(count > 0);
        view.switch.set_visible(count > 0);
        view.switch.set_label(&if any_open {
            gettext("Close Rooms")
        } else {
            gettext("Open Rooms")
        });
        let (on, off) = if any_open {
            ("destructive-action", "suggested-action")
        } else {
            ("suggested-action", "destructive-action")
        };
        view.switch.add_css_class(on);
        view.switch.remove_css_class(off);
        let shown = format!("{board:?} {people:?}");
        if *self.shown.borrow() == shown {
            return;
        }
        *self.shown.borrow_mut() = shown;
        let body = if board.loaded.is_none() && board.failed {
            self.load_failed()
        } else if board.loaded.is_none() {
            waiting(&gettext("Loading breakout rooms…"))
        } else if matches!(board.running, Some(RoomsRequest::Create { .. })) {
            waiting(&gettext("We are creating your rooms…"))
        } else if count == 0 {
            self.create_page(people.len(), busy)
        } else {
            self.rooms_page(&board, &people)
        };
        view.body.set_child(Some(&body));
    }

    fn load_failed(self: &Rc<Self>) -> gtk::Widget {
        let again = gtk::Button::builder()
            .label(gettext("Try Again"))
            .halign(gtk::Align::Center)
            .css_classes(["pill"])
            .build();
        let weak = Rc::downgrade(self);
        again.connect_clicked(move |_| {
            if let Some(this) = weak.upgrade() {
                this.request(RoomsRequest::Load);
            }
        });
        adw::StatusPage::builder()
            .title(gettext("We can't load breakout rooms info right now"))
            .child(&again)
            .build()
            .upcast()
    }

    fn create_page(self: &Rc<Self>, people: usize, busy: bool) -> gtk::Widget {
        let group = adw::PreferencesGroup::builder()
            .description(gettext(
                "See your rooms and set them up the way you want, all right here.",
            ))
            .build();
        let count = adw::SpinRow::with_range(1.0, MOST_ROOMS as f64, 1.0);
        count.set_title(&gettext("How many rooms do you need?"));
        count.set_value(self.count.get() as f64);
        group.add(&count);
        let choices = adw::PreferencesGroup::new();
        let automatic = gtk::CheckButton::new();
        let manual = gtk::CheckButton::builder().group(&automatic).build();
        let row = |check: &gtk::CheckButton, title: &str| {
            let row = adw::ActionRow::builder()
                .title(title)
                .activatable_widget(check)
                .build();
            row.add_prefix(check);
            choices.add(&row);
            row
        };
        let automatic_row = row(&automatic, &automatic_label(people, self.count.get()));
        row(&manual, &gettext("Manually assign people to rooms"));
        if self.automatic.get() {
            automatic.set_active(true);
        } else {
            manual.set_active(true);
        }
        let weak = Rc::downgrade(self);
        automatic.connect_toggled(move |check| {
            if let Some(this) = weak.upgrade() {
                this.automatic.set(check.is_active());
            }
        });
        let weak = Rc::downgrade(self);
        count.connect_value_notify(move |count| {
            if let Some(this) = weak.upgrade() {
                this.count.set(count.value() as usize);
                automatic_row.set_title(&automatic_label(people, this.count.get()));
            }
        });
        let create = gtk::Button::builder()
            .label(gettext("Create Rooms"))
            .halign(gtk::Align::Center)
            .css_classes(["pill", "suggested-action"])
            .sensitive(!busy)
            .build();
        let weak = Rc::downgrade(self);
        create.connect_clicked(move |_| {
            if let Some(this) = weak.upgrade() {
                this.create();
            }
        });
        let page = gtk::Box::new(gtk::Orientation::Vertical, 24);
        page.append(&group);
        page.append(&choices);
        page.append(&create);
        page.upcast()
    }

    fn create(self: &Rc<Self>) {
        let count = self.count.get();
        let people = if self.automatic.get() {
            random_groups(self.everybody(), count)
        } else {
            Vec::new()
        };
        let names = (1..=count).map(room_name).collect();
        self.request(RoomsRequest::Create { names, people });
    }

    fn rooms_page(self: &Rc<Self>, board: &Board, people: &[(String, String)]) -> gtk::Widget {
        let page = gtk::Box::new(gtk::Orientation::Vertical, 24);
        let unassigned: Vec<_> = people
            .iter()
            .filter(|(mri, _)| !board.is_assigned(mri))
            .collect();
        if !unassigned.is_empty() {
            let shuffle = gtk::Button::builder()
                .label(gettext("Shuffle"))
                .valign(gtk::Align::Center)
                .css_classes(["flat"])
                .action_name("rooms.shuffle")
                .build();
            let group = adw::PreferencesGroup::builder()
                .title(format!("{} ({})", gettext("Unassigned"), unassigned.len()))
                .header_suffix(&shuffle)
                .build();
            for (mri, name) in unassigned {
                group.add(&self.person_row(board, mri, name, None));
            }
            page.append(&group);
        }
        for room in board.rooms() {
            page.append(&self.room_group(board, room));
        }
        page.upcast()
    }

    fn room_group(self: &Rc<Self>, board: &Board, room: &BreakoutRoom) -> adw::PreferencesGroup {
        let open = board.is_open(room);
        let thread = room.target.thread_id.as_str();
        let menu = gio::Menu::new();
        let target = thread.to_variant();
        for (label, action) in [
            (
                if open {
                    gettext("Close")
                } else {
                    gettext("Open")
                },
                "rooms.switch",
            ),
            (gettext("Rename…"), "rooms.rename"),
            (gettext("Delete…"), "rooms.delete"),
        ] {
            let item = gio::MenuItem::new(Some(&label), None);
            item.set_action_and_target_value(Some(action), Some(&target));
            menu.append_item(&item);
        }
        let more = gtk::MenuButton::builder()
            .icon_name("view-more-symbolic")
            .tooltip_text(tr!("Options for {name}", name = room.name))
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .menu_model(&menu)
            .build();
        let group = adw::PreferencesGroup::builder()
            // Read as markup.
            .title(glib::markup_escape_text(&room.name))
            .description(if open {
                // Translators: a breakout room people can be in.
                crate::i18n::pgettext("breakout room", "Open")
            } else {
                crate::i18n::pgettext("breakout room", "Closed")
            })
            .header_suffix(&more)
            .build();
        for person in &room.people {
            let known = self.names.borrow().get(&person.mri).cloned();
            let name = known.unwrap_or_else(|| gettext("Someone"));
            group.add(&self.person_row(board, &person.mri, &name, Some(thread)));
        }
        if room.people.is_empty() {
            let empty = adw::ActionRow::builder()
                .title(gettext("This room is empty"))
                .css_classes(["dim-label"])
                .build();
            group.add(&empty);
        }
        group
    }

    /// A person and the room they belong to.
    fn person_row(
        self: &Rc<Self>,
        board: &Board,
        mri: &str,
        name: &str,
        inside: Option<&str>,
    ) -> adw::ComboRow {
        let names = gtk::StringList::new(&[&gettext("Unassigned")]);
        let mut threads = vec![None];
        for room in board.rooms() {
            names.append(&room.name);
            threads.push(Some(room.target.thread_id.clone()));
        }
        let selected = threads.iter().position(|room| room.as_deref() == inside);
        let row = adw::ComboRow::builder()
            .use_markup(false)
            .title(name)
            .model(&names)
            .selected(selected.unwrap_or(0) as u32)
            .sensitive(board.running.is_none())
            .build();
        let weak = Rc::downgrade(self);
        let mri = mri.to_owned();
        row.connect_selected_notify(move |row| {
            let to = threads.get(row.selected() as usize).cloned();
            let (Some(this), Some(to)) = (weak.upgrade(), to) else {
                return;
            };
            let mri = mri.clone();
            // The answer builds the rows again: not while this one still tells of the change.
            glib::idle_add_local_once(move || {
                let change = this.board.borrow().moved(&mri, to.as_deref());
                if !change.is_empty() {
                    this.request(RoomsRequest::Change(change));
                }
            });
        });
        row
    }

    fn add_room(self: &Rc<Self>) {
        let name = room_name(self.board.borrow().rooms().len() + 1);
        self.request(RoomsRequest::Add { name });
    }

    fn switch_all(self: &Rc<Self>) {
        let (open, rooms) = {
            let board = self.board.borrow();
            let open = board.any_open();
            (open, board.targets(open))
        };
        self.request(if open {
            RoomsRequest::Close(rooms)
        } else {
            RoomsRequest::Open(rooms)
        });
    }

    fn switch_room(self: &Rc<Self>, room: &BreakoutRoom) {
        let rooms = vec![room.target.clone()];
        let open = self.board.borrow().is_open(room);
        self.request(if open {
            RoomsRequest::Close(rooms)
        } else {
            RoomsRequest::Open(rooms)
        });
    }

    fn shuffle(self: &Rc<Self>) {
        let rooms = self.board.borrow().shuffled(self.everybody());
        self.request(RoomsRequest::Change(rooms));
    }

    fn rename(self: &Rc<Self>, room: &BreakoutRoom) {
        let room = room.clone();
        let name = room.name.clone();
        self.ask_text(&gettext("Rename Room"), &gettext("Rename"), &name, {
            move |this, name| {
                // As it is now: people may have moved while you typed.
                let now = this.board.borrow().room(&room.target.thread_id).cloned();
                if let Some(mut room) = now.filter(|room| room.name != name) {
                    room.name = name;
                    this.request(RoomsRequest::Change(vec![room]));
                }
            }
        });
    }

    fn announce(self: &Rc<Self>) {
        let title = gettext("Make an Announcement");
        self.ask_text(&title, &gettext("Send"), "", |this, message| {
            let rooms = this.board.borrow().targets(true);
            if !rooms.is_empty() {
                this.request(RoomsRequest::Announce { rooms, message });
            }
        });
    }

    fn ask_text(
        self: &Rc<Self>,
        title: &str,
        answer: &str,
        text: &str,
        run: impl Fn(&Rc<Rooms>, String) + 'static,
    ) {
        let entry = gtk::Entry::builder()
            .text(text)
            .activates_default(true)
            .build();
        entry.update_property(&[gtk::accessible::Property::Label(title)]);
        let dialog = adw::AlertDialog::builder()
            .heading(title)
            .extra_child(&entry)
            .build();
        dialog.add_responses(&[("cancel", &gettext("Cancel")), ("run", answer)]);
        dialog.set_response_appearance("run", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("run"));
        dialog.set_response_enabled("run", !text.trim().is_empty());
        let weak = dialog.downgrade();
        entry.connect_changed(move |entry| {
            if let Some(dialog) = weak.upgrade() {
                dialog.set_response_enabled("run", !entry.text().trim().is_empty());
            }
        });
        dialog.set_focus(Some(&entry));
        self.ask(&dialog, move |this| {
            run(this, entry.text().trim().to_owned());
        });
    }

    fn ask_delete(self: &Rc<Self>, room: &BreakoutRoom) {
        let dialog = adw::AlertDialog::new(Some(&tr!("Delete {name}?", name = room.name)), None);
        dialog.add_responses(&[("cancel", &gettext("Cancel")), ("run", &gettext("Delete"))]);
        dialog.set_response_appearance("run", adw::ResponseAppearance::Destructive);
        let target = room.target.clone();
        self.ask(&dialog, move |this| {
            this.request(RoomsRequest::Delete(target.clone()));
        });
    }

    fn ask_delete_all(self: &Rc<Self>) {
        let dialog = adw::AlertDialog::new(
            Some(&gettext("Remove Rooms?")),
            Some(&gettext("This will delete all existing rooms.")),
        );
        dialog.add_responses(&[
            ("cancel", &gettext("Cancel")),
            ("run", &gettext("Remove Rooms")),
        ]);
        dialog.set_response_appearance("run", adw::ResponseAppearance::Destructive);
        self.ask(&dialog, |this| this.request(RoomsRequest::DeleteAll));
    }

    fn ask(self: &Rc<Self>, dialog: &adw::AlertDialog, run: impl Fn(&Rc<Rooms>) + 'static) {
        let weak = Rc::downgrade(self);
        dialog.connect_response(Some("run"), move |_, _| {
            if let Some(this) = weak.upgrade() {
                run(&this);
            }
        });
        if let Some(view) = self.view.borrow().as_ref() {
            dialog.present(Some(&view.dialog));
        }
    }

    fn show_settings(self: &Rc<Self>) {
        let settings = {
            let board = self.board.borrow();
            board.loaded.as_ref().map(|loaded| loaded.settings.clone())
        };
        let view = self.view.borrow();
        if let Some((view, settings)) = view.as_ref().zip(settings) {
            view.pages.push(&self.settings_page(settings));
        }
    }

    fn settings_page(self: &Rc<Self>, settings: RoomSettings) -> adw::NavigationPage {
        let group = adw::PreferencesGroup::new();
        let toggle = |title: &str, on: bool| {
            let row = adw::SwitchRow::builder().title(title).active(on).build();
            row.set_title_lines(0);
            group.add(&row);
            row
        };
        let choose = toggle(
            &gettext("Let people choose their own rooms"),
            settings.choose_own_room,
        );
        let back = toggle(
            &gettext("Let people return to the main meeting"),
            settings.return_to_main,
        );
        let moves = toggle(
            &gettext("Automatically move people to rooms"),
            settings.move_automatically,
        );
        let limited = toggle(&gettext("Set a time limit"), settings.minutes > 0);
        limited.set_subtitle(&gettext(
            "We'll move everyone back to the main meeting when the time expires.",
        ));
        let limits = limits_with(settings.minutes);
        let labels: Vec<String> = limits.iter().map(|limit| limit_label(*limit)).collect();
        let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
        let minutes = if settings.minutes > 0 {
            settings.minutes
        } else {
            DEFAULT_LIMIT
        };
        let selected = limits.iter().position(|limit| *limit == minutes);
        let limit = adw::ComboRow::builder()
            .title(gettext("Time Limit"))
            .model(&gtk::StringList::new(&labels))
            .selected(selected.unwrap_or(0) as u32)
            .build();
        limited
            .bind_property("active", &limit, "visible")
            .sync_create()
            .build();
        group.add(&limit);
        let save = gtk::Button::builder()
            .label(gettext("Save"))
            .css_classes(["suggested-action"])
            .build();
        let weak = Rc::downgrade(self);
        save.connect_clicked(move |_| {
            let Some(this) = weak.upgrade() else {
                return;
            };
            let mut settings = settings.clone();
            settings.choose_own_room = choose.is_active();
            settings.return_to_main = back.is_active();
            settings.move_automatically = moves.is_active();
            settings.minutes = if limited.is_active() {
                let picked = limits.get(limit.selected() as usize);
                picked.copied().unwrap_or(DEFAULT_LIMIT)
            } else {
                0
            };
            if let Some(view) = this.view.borrow().as_ref() {
                view.pages.pop();
            }
            this.request(RoomsRequest::SaveSettings(settings));
        });
        let header = adw::HeaderBar::new();
        header.pack_end(&save);
        let body = adw::PreferencesPage::new();
        body.add(&group);
        let page = adw::ToolbarView::new();
        page.add_top_bar(&header);
        page.set_content(Some(&body));
        adw::NavigationPage::new(&page, &gettext("Rooms Settings"))
    }
}

/// The limits to pick from, with one that Teams set to something else.
fn limits_with(minutes: u32) -> Vec<u32> {
    let mut limits = LIMITS.to_vec();
    if minutes > 0 && !limits.contains(&minutes) {
        limits.push(minutes);
        limits.sort_unstable();
    }
    limits
}

fn waiting(text: &str) -> gtk::Widget {
    let page = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(18)
        .valign(gtk::Align::Center)
        .margin_top(96)
        .build();
    let spinner = adw::Spinner::builder()
        .width_request(32)
        .height_request(32)
        .build();
    let label = gtk::Label::builder()
        .label(text)
        .wrap(true)
        .wrap_mode(pango::WrapMode::WordChar)
        .justify(gtk::Justification::Center)
        .build();
    page.append(&spinner);
    page.append(&label);
    page.upcast()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(thread: &str) -> MeetingTarget {
        MeetingTarget {
            thread_id: thread.to_owned(),
            message_id: None,
            tenant_id: String::new(),
            organizer_id: String::new(),
            meeting_data: None,
        }
    }

    fn board(rooms: &[(&str, &[&str])]) -> Board {
        let rooms = rooms.iter().map(|(thread, people)| {
            let mut room = BreakoutRoom::new((*thread).to_owned(), target(thread));
            room.people = people.iter().map(|mri| room_person(mri)).collect();
            room
        });
        Board {
            loaded: Some(MeetingRooms {
                rooms: rooms.collect(),
                ..MeetingRooms::default()
            }),
            ..Board::default()
        }
    }

    #[test]
    fn a_person_leaves_one_room_for_another() {
        let board = board(&[("a", &["ana", "ben"]), ("b", &[]), ("c", &["cleo"])]);
        let moved = board.moved("ana", Some("b"));
        assert_eq!(moved.len(), 2);
        assert_eq!(moved[0].people, [room_person("ben")]);
        assert_eq!(moved[1].people, [room_person("ana")]);
        assert_eq!(board.moved("ana", None).len(), 1);
        assert!(board.moved("ana", Some("a")).is_empty());
        assert!(board.is_assigned("cleo") && !board.is_assigned("dan"));
    }

    #[test]
    fn opened_and_closed_rooms_are_remembered_though_the_list_calls_them_closed() {
        let mut board = board(&[("a", &[]), ("b", &[])]);
        let rooms = board.loaded.clone().expect("rooms");
        assert!(board.start(&RoomsRequest::Open(vec![target("a")])));
        // One request at a time.
        assert!(!board.start(&RoomsRequest::Load));
        board.settle(Ok(rooms.clone()));
        assert_eq!(board.targets(true), [target("a")]);
        assert_eq!(board.targets(false), [target("b")]);
        board.start(&RoomsRequest::Close(vec![target("a")]));
        board.settle(Err("no".to_owned()));
        assert!(board.failed && board.any_open());
        board.start(&RoomsRequest::Close(vec![target("a")]));
        board.settle(Ok(rooms));
        assert!(!board.failed && !board.any_open());
        // Rooms that cannot be read are not shown as they were.
        board.start(&RoomsRequest::Load);
        board.settle(Err("no".to_owned()));
        assert!(board.failed && board.loaded.is_none());
    }

    #[test]
    fn shuffling_leaves_people_who_are_in_their_room() {
        let board = board(&[("a", &["ana", "ben"]), ("b", &["cleo"])]);
        let rooms = board.shuffled(vec![room_person("ben"), room_person("dan")]);
        assert!(rooms[0].people.contains(&room_person("ana")));
        assert!(rooms[1].people.contains(&room_person("cleo")));
        let count: Vec<_> = rooms.iter().map(|room| room.people.len()).collect();
        assert_eq!(count, [2, 2]);
    }

    #[test]
    fn people_are_spread_evenly() {
        let people: Vec<_> = ["a", "b", "c", "d", "e"].map(room_person).into();
        let groups = random_groups(people.clone(), 2);
        assert_eq!(groups.iter().map(Vec::len).collect::<Vec<_>>(), [3, 2]);
        let mut all: Vec<_> = groups.into_iter().flatten().map(|one| one.mri).collect();
        all.sort();
        assert_eq!(all, ["a", "b", "c", "d", "e"]);
        assert!(random_groups(people, 0).is_empty());
    }

    #[test]
    fn a_limit_teams_set_can_stay() {
        assert_eq!(limits_with(0), LIMITS);
        assert_eq!(limits_with(25)[4], 25);
        assert_eq!(limit_label(90), "1:30");
    }
}
