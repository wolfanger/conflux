//! Who is in the open chat: the header's button with the people, adding and removing them, the
//! group's name and picture, and leaving it.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use chatsvc::{HistoryShare, INVALID_TOPIC_CHARACTER, MAX_HISTORY_DAYS, MAX_TOPIC_LENGTH};
use chatsvc::{TopicProblem, topic_problem};
use gtk::{glib, pango};
use store::{ChatRecord, MemberRecord};

use super::form::{Form, PictureOf, choice, choose_picture, confirm, entry, toast, went_wrong};
use super::new_chat::{Pick, known_people, results};
use super::{Ctx, Target};
use crate::backend::chats::ChatChange;
use crate::backend::{Command, Found};
use crate::i18n::{gettext, tr};

/// Teams lets nobody be removed from a chat of two.
const MIN_MEMBERS_FOR_REMOVAL: usize = 3;
const LIST_HEIGHT: i32 = 300;
const RESULT_LIMIT: usize = 6;
/// A chat named after many people would fill the whole question.
const SHOWN_TITLE: usize = 60;

/// What you may do with a chat, as Teams allows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Rights {
    /// A chat of two: adding someone starts a new group chat.
    one_on_one: bool,
    /// Its people are shown.
    group: bool,
    add: bool,
    /// Removing others and leaving.
    remove: bool,
    /// Its name and picture.
    edit: bool,
}

fn rights(chat: &ChatRecord, me: Option<&str>) -> Rights {
    let member = me.is_some()
        && chat
            .members
            .iter()
            .any(|member| member.user_id.as_deref() == me);
    let one_on_one = chat.kind.eq_ignore_ascii_case("oneOnOne");
    let alone = chat.id.starts_with(crate::calls::NOTES_PREFIX) || crate::calls::is_echo_chat(chat);
    Rights {
        one_on_one: one_on_one && !alone,
        group: !one_on_one && !alone,
        add: member && !alone,
        remove: member && !one_on_one && chat.members.len() >= MIN_MEMBERS_FOR_REMOVAL,
        edit: member && chat.kind.eq_ignore_ascii_case("group"),
    }
}

/// People and agents together by name, as Teams lists them.
fn everyone(chat: &ChatRecord) -> Vec<&MemberRecord> {
    let mut all: Vec<&MemberRecord> = chat.members.iter().chain(&chat.bots).collect();
    all.sort_by_cached_key(|member| store::name_sort_key(&member.display_name));
    all
}

fn heading(chat: &ChatRecord) -> String {
    if chat.bots.is_empty() {
        return tr!("Participants ({count})", count = chat.members.len());
    }
    format!(
        "{}, {}",
        tr!("People ({count})", count = chat.members.len()),
        tr!("Agents ({count})", count = chat.bots.len()),
    )
}

fn leave_text(members: usize) -> String {
    match members {
        0 | 1 => gettext(
            "The other members see that you left. You can only come back if someone adds you.",
        ),
        2 => gettext(
            "The other member sees that you left. You can only come back if someone adds you.",
        ),
        count => tr!(
            "The {count} other members see that you left. You can only come back if someone adds you.",
            count = count - 1,
        ),
    }
}

fn name_problem(topic: &str) -> Option<String> {
    Some(match topic_problem(topic)? {
        TopicProblem::TooLong => tr!(
            "Your group name can't be longer than {max} characters.",
            max = MAX_TOPIC_LENGTH,
        ),
        TopicProblem::InvalidCharacter => tr!(
            "'{character}' is not a valid character in group names.",
            character = INVALID_TOPIC_CHARACTER,
        ),
    })
}

pub(super) fn short(title: &str) -> String {
    if title.chars().count() <= SHOWN_TITLE {
        return title.to_owned();
    }
    let start: String = title.chars().take(SHOWN_TITLE).collect();
    format!("{}…", start.trim_end())
}

fn record(person: &Found) -> MemberRecord {
    MemberRecord {
        user_id: Some(person.user_id.clone()),
        display_name: person.name.clone(),
    }
}

/// Everyone of the new group chat made from a chat of two: the other one first, then the picked.
fn new_group(chat: &ChatRecord, me: Option<&str>, picked: &[Pick]) -> Vec<Found> {
    let others = chat.members.iter().filter_map(|member| {
        let user_id = member
            .user_id
            .clone()
            .filter(|id| Some(id.as_str()) != me)?;
        Some(Found {
            user_id,
            name: member.display_name.clone(),
            mail: None,
        })
    });
    others
        .chain(picked.iter().map(|pick| pick.person.clone()))
        .collect()
}

async fn change(context: &Ctx, chat_id: &str, change: ChatChange) -> Result<(), String> {
    let (reply, answer) = async_channel::bounded(1);
    context.backend.send(Command::ChangeChat {
        chat_id: chat_id.to_owned(),
        change,
        reply,
    });
    match answer.recv().await {
        Ok(Ok(())) => Ok(()),
        // The reason is in the log.
        Ok(Err(_)) | Err(_) => Err(went_wrong()),
    }
}

type NextChat = Box<dyn Fn(&str) -> Option<String>>;
type ChatLeft = Box<dyn Fn(&str, Option<&str>)>;

/// What the window does for it.
pub struct Doors {
    pub open_chat: Box<dyn Fn(&str)>,
    /// New Chat with these people picked.
    pub new_chat: Box<dyn Fn(Vec<Found>)>,
    /// The chat after this one in the list, or before the last one.
    pub next: NextChat,
    /// You left this chat; the next one takes its place.
    pub left: ChatLeft,
}

pub struct ChatPeople {
    /// A group's people.
    pub button: gtk::MenuButton,
    /// Beside a chat of two.
    pub add: gtk::Button,
    count: gtk::Label,
    context: Ctx,
    /// The open chat. What the popover and the dialogs do is for the chat they were opened for.
    chat_id: RefCell<Option<String>>,
    doors: RefCell<Option<Doors>>,
}

impl ChatPeople {
    pub fn new(context: Ctx) -> Rc<ChatPeople> {
        let count = gtk::Label::new(None);
        let content = gtk::Box::builder().spacing(6).build();
        content.append(&gtk::Image::from_icon_name("system-users-symbolic"));
        content.append(&count);
        let button = gtk::MenuButton::builder()
            .child(&content)
            .tooltip_text(gettext("View and Add Participants"))
            .css_classes(["flat"])
            .visible(false)
            .build();
        let add = gtk::Button::builder()
            .icon_name("contact-new-symbolic")
            .tooltip_text(gettext("Add People"))
            .visible(false)
            .build();
        let this = Rc::new(ChatPeople {
            button,
            add,
            count,
            context,
            chat_id: RefCell::default(),
            doors: RefCell::default(),
        });
        let weak = Rc::downgrade(&this);
        // The people of the moment it opens.
        this.button.set_create_popup_func(move |button| {
            if let Some(this) = weak.upgrade() {
                button.set_popover(this.popover().as_ref());
            }
        });
        let weak = Rc::downgrade(&this);
        this.add.connect_clicked(move |_| {
            if let Some(this) = weak.upgrade() {
                let open = this.chat_id.borrow().clone();
                if let Some(id) = open {
                    this.add_people(&id);
                }
            }
        });
        this
    }

    pub fn connect(&self, doors: Doors) {
        self.doors.replace(Some(doors));
    }

    /// For the open conversation; `None`, or a channel, has no such button.
    pub fn show(&self, target: Option<&Target>) {
        let offered = self.context.backend.capabilities().change_chats;
        let id = target.filter(|target| offered && !target.channel);
        let id = id.map(|target| target.id.clone());
        let before = self.chat_id.replace(id.clone());
        if before != id {
            // Its people are those of the chat before.
            self.button.popdown();
        }
        let chat = id.and_then(|id| self.chat(&id));
        let may = chat.as_ref().map(|chat| self.rights(chat));
        let may = may.unwrap_or_default();
        self.add.set_visible(may.one_on_one && may.add);
        self.button.set_visible(may.group);
        if let Some(chat) = chat {
            let count = chat.members.len();
            self.count.set_label(&count.to_string());
            self.button
                .update_property(&[gtk::accessible::Property::Label(&heading(&chat))]);
        }
    }

    fn chat(&self, id: &str) -> Option<ChatRecord> {
        self.context.backend.store.chat(id).ok().flatten()
    }

    fn rights(&self, chat: &ChatRecord) -> Rights {
        rights(chat, self.context.me().as_deref())
    }

    fn near(&self) -> gtk::Widget {
        self.button.clone().upcast()
    }

    fn popover(self: &Rc<Self>) -> Option<gtk::Popover> {
        let id = self.chat_id.borrow().clone()?;
        let chat = self.chat(&id)?;
        let may = self.rights(&chat);
        let content = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .width_request(280)
            .build();
        content.append(
            &gtk::Label::builder()
                .label(heading(&chat))
                .xalign(0.0)
                .margin_start(6)
                .margin_top(6)
                .css_classes(["heading"])
                .build(),
        );
        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["chat-people"])
            .build();
        list.update_property(&[gtk::accessible::Property::Label(&heading(&chat))]);
        content.append(
            &gtk::ScrolledWindow::builder()
                .hscrollbar_policy(gtk::PolicyType::Never)
                .propagate_natural_height(true)
                .max_content_height(LIST_HEIGHT)
                .child(&list)
                .build(),
        );
        let me = self.context.me();
        for member in everyone(&chat) {
            list.append(&self.person_row(&id, member, me.as_deref(), may));
        }
        let weak = Rc::downgrade(self);
        let people: Vec<MemberRecord> = everyone(&chat).into_iter().cloned().collect();
        list.connect_row_activated(move |_, row| {
            let member = usize::try_from(row.index())
                .ok()
                .and_then(|index| people.get(index));
            if let (Some(this), Some(member)) = (weak.upgrade(), member) {
                this.button.popdown();
                this.chat_with(member);
            }
        });
        if may.add {
            content.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
            let actions = gtk::Box::new(gtk::Orientation::Vertical, 0);
            actions.append(&self.action(&id, &gettext("Add People…"), |this, id| {
                this.add_people(id)
            }));
            if may.edit {
                actions.append(&self.action(&id, &gettext("Name Group Chat…"), |this, id| {
                    this.rename(id)
                }));
                actions.append(&self.action(&id, &gettext("Change Picture…"), |this, id| {
                    this.change_picture(id);
                }));
            }
            if may.remove {
                actions
                    .append(&self.action(&id, &gettext("Leave Chat…"), |this, id| this.leave(id)));
            }
            content.append(&actions);
        }
        Some(gtk::Popover::builder().child(&content).build())
    }

    fn action(
        self: &Rc<Self>,
        chat_id: &str,
        label: &str,
        run: impl Fn(&Rc<ChatPeople>, &str) + 'static,
    ) -> gtk::Button {
        let button = gtk::Button::builder()
            .child(&gtk::Label::builder().label(label).xalign(0.0).build())
            .css_classes(["flat", "chat-people-action"])
            .build();
        let (weak, id) = (Rc::downgrade(self), chat_id.to_owned());
        button.connect_clicked(move |_| {
            if let Some(this) = weak.upgrade() {
                this.button.popdown();
                run(&this, &id);
            }
        });
        button
    }

    fn person_row(
        self: &Rc<Self>,
        chat_id: &str,
        member: &MemberRecord,
        me: Option<&str>,
        may: Rights,
    ) -> gtk::ListBoxRow {
        let user_id = member.user_id.as_deref();
        let mine = user_id.is_some() && user_id == me;
        let line = gtk::Box::builder()
            .spacing(12)
            .margin_top(6)
            .margin_bottom(6)
            .margin_start(6)
            .margin_end(6)
            .build();
        line.append(&self.context.avatar(user_id, &member.display_name, 32));
        let names = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .valign(gtk::Align::Center)
            .hexpand(true)
            .build();
        names.append(
            &gtk::Label::builder()
                .label(&member.display_name)
                .xalign(0.0)
                .ellipsize(pango::EllipsizeMode::End)
                .build(),
        );
        let kind = if mine {
            Some(gettext("You"))
        } else if member.is_bot() {
            Some(gettext("Agent"))
        } else {
            None
        };
        if let Some(kind) = kind {
            names.append(
                &gtk::Label::builder()
                    .label(kind)
                    .xalign(0.0)
                    .css_classes(["caption", "dimmed"])
                    .build(),
            );
        }
        line.append(&names);
        if may.remove && !mine && user_id.is_some() {
            let remove = gtk::Button::builder()
                .icon_name("window-close-symbolic")
                .tooltip_text(gettext("Remove From Chat"))
                .valign(gtk::Align::Center)
                .css_classes(["flat", "circular"])
                .build();
            let (weak, id, member) = (Rc::downgrade(self), chat_id.to_owned(), member.clone());
            remove.connect_clicked(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.button.popdown();
                    this.remove(&id, &member);
                }
            });
            line.append(&remove);
        }
        gtk::ListBoxRow::builder()
            .child(&line)
            .activatable(!mine && !member.is_bot() && user_id.is_some())
            .build()
    }

    /// Your chat with someone of the group, or a new one.
    fn chat_with(&self, member: &MemberRecord) {
        let known = known_people(&self.context);
        let chat = known
            .iter()
            .find(|pick| Some(&pick.person.user_id) == member.user_id.as_ref())
            .and_then(|pick| pick.chat_id.clone());
        let doors = self.doors.borrow();
        let Some(doors) = doors.as_ref() else {
            return;
        };
        match (chat, &member.user_id) {
            (Some(chat), _) => (doors.open_chat)(&chat),
            (None, Some(user_id)) => (doors.new_chat)(vec![Found {
                user_id: user_id.clone(),
                name: member.display_name.clone(),
                mail: None,
            }]),
            (None, None) => {}
        }
    }

    fn remove(self: &Rc<Self>, chat_id: &str, member: &MemberRecord) {
        let (Some(chat), Some(user_id)) = (self.chat(chat_id), member.user_id.clone()) else {
            return;
        };
        let text = if member.is_bot() {
            gettext("The agent's app is removed from this chat.")
        } else {
            gettext("They'll still have access to the chat history.")
        };
        let title = tr!(
            "Remove {name} from the conversation?",
            name = short(&member.display_name),
        );
        let this = self.clone();
        confirm(
            &self.near(),
            &title,
            &text,
            &gettext("Remove"),
            None,
            move || {
                let user_id = user_id.clone();
                this.send(&chat.id, ChatChange::Remove { user_id }, |_, _| {});
            },
        );
    }

    fn leave(self: &Rc<Self>, chat_id: &str) {
        let Some(chat) = self.chat(chat_id) else {
            return;
        };
        let this = self.clone();
        confirm(
            &self.near(),
            &tr!("Leave \"{title}\"?", title = short(&chat.display_title())),
            &leave_text(chat.members.len()),
            &gettext("Leave"),
            None,
            move || {
                // Asked now: once left, the chat is no longer in the list.
                let doors = this.doors.borrow();
                let next = doors.as_ref().and_then(|doors| (doors.next)(&chat.id));
                drop(doors);
                this.send(&chat.id, ChatChange::Leave, move |this, chat_id| {
                    if let Some(doors) = this.doors.borrow().as_ref() {
                        (doors.left)(chat_id, next.as_deref());
                    }
                });
            },
        );
    }

    fn change_picture(self: &Rc<Self>, chat_id: &str) {
        let Some(chat) = self.chat(chat_id) else {
            return;
        };
        let this = self.clone();
        choose_picture(&self.near(), PictureOf::Chat, move |_, picture| {
            this.send(&chat.id, ChatChange::Picture(picture), |_, _| {});
        });
    }

    /// Sends it; a notice says when it did not work, `done` runs when it did.
    fn send(
        self: &Rc<Self>,
        chat_id: &str,
        what: ChatChange,
        done: impl FnOnce(&ChatPeople, &str) + 'static,
    ) {
        let (this, chat_id) = (self.clone(), chat_id.to_owned());
        glib::spawn_future_local(async move {
            match change(&this.context, &chat_id, what).await {
                Ok(()) => done(&this, &chat_id),
                Err(problem) => toast(&this.near(), &problem),
            }
        });
    }

    fn rename(self: &Rc<Self>, chat_id: &str) {
        let Some(chat) = self.chat(chat_id) else {
            return;
        };
        let form = Form::new(&gettext("Name Group Chat"), &gettext("Save"));
        let name = entry(&gettext("Group name"), &chat.title);
        form.group("").add(&name);
        form.checks(&name);
        let typed = name.clone();
        form.set_ready(move || match name_problem(typed.text().trim()) {
            Some(problem) => Err(problem),
            None => Ok(true),
        });
        let (context, typed) = (self.context.clone(), name.clone());
        form.submit(move || {
            let topic = typed.text().trim().to_owned();
            if topic == chat.title.trim() {
                return None;
            }
            let (context, chat_id) = (context.clone(), chat.id.clone());
            Some(async move { change(&context, &chat_id, ChatChange::Rename(topic)).await })
        });
        form.present(&self.near());
        name.grab_focus();
    }

    fn add_people(self: &Rc<Self>, chat_id: &str) {
        let Some(chat) = self.chat(chat_id) else {
            return;
        };
        let one_on_one = self.rights(&chat).one_on_one;
        let form = Form::new(&gettext("Add People"), &gettext("Add"));
        form.dialog.set_content_height(560);
        let picker = Picker::new(&self.context, &chat, &form);
        let share = (!one_on_one).then(|| share_choice(&form));
        let picks = picker.clone();
        form.set_ready(move || Ok(!picks.picked.borrow().is_empty()));
        let this = self.clone();
        let picks = picker.clone();
        form.submit(move || {
            let picked = picks.picked.borrow().clone();
            let Some(share) = share.as_ref() else {
                let people = new_group(&chat, this.context.me().as_deref(), &picked);
                if let Some(doors) = this.doors.borrow().as_ref() {
                    (doors.new_chat)(people);
                }
                return None;
            };
            let what = ChatChange::Add {
                people: picked.iter().map(|pick| record(&pick.person)).collect(),
                share: share(),
            };
            let (context, chat_id) = (this.context.clone(), chat.id.clone());
            Some(async move { change(&context, &chat_id, what).await })
        });
        form.present(&self.near());
        picker.search.grab_focus();
    }
}

/// How much of what was written before the new people see.
fn share_choice(form: &Form) -> impl Fn() -> HistoryShare + 'static {
    let group = form.group(&gettext("Chat History"));
    let checks = choice(
        &group,
        &[
            (gettext("Don't include chat history"), String::new()),
            (
                gettext("Include history from the past number of days:"),
                String::new(),
            ),
            (gettext("Include all chat history"), String::new()),
        ],
        0,
    );
    let days = gtk::SpinButton::with_range(1.0, f64::from(MAX_HISTORY_DAYS), 1.0);
    days.set_valign(gtk::Align::Center);
    days.update_property(&[gtk::accessible::Property::Label(&gettext("Days"))]);
    if let Some(row) = checks[1]
        .ancestor(adw::ActionRow::static_type())
        .and_downcast::<adw::ActionRow>()
    {
        row.set_title_lines(0);
        row.add_suffix(&days);
    }
    // A click into the number or a change of it, but not the Tab key passing by: that would share
    // history nobody chose to share.
    let some = checks[1].clone();
    days.connect_changed(move |_| some.set_active(true));
    let some = checks[1].clone();
    let click = gtk::GestureClick::new();
    click.set_propagation_phase(gtk::PropagationPhase::Capture);
    click.connect_pressed(move |_, _, _, _| some.set_active(true));
    days.add_controller(click);
    move || {
        if checks[2].is_active() {
            HistoryShare::All
        } else if checks[1].is_active() {
            // Typed and not left yet: the button takes the number only then.
            days.update();
            HistoryShare::Days(u32::try_from(days.value_as_int()).unwrap_or(1))
        } else {
            HistoryShare::None
        }
    }
}

/// Finds people and keeps the ones picked.
struct Picker {
    context: Ctx,
    search: gtk::SearchEntry,
    chosen: gtk::ListBox,
    found: gtk::ListBox,
    /// Who is in the chat already, and is not offered.
    within: Vec<Pick>,
    picked: RefCell<Vec<Pick>>,
    turn: Cell<u32>,
    form: std::rc::Weak<Form>,
}

impl Picker {
    fn new(context: &Ctx, chat: &ChatRecord, form: &Rc<Form>) -> Rc<Picker> {
        let list = || {
            gtk::ListBox::builder()
                .selection_mode(gtk::SelectionMode::None)
                .css_classes(["boxed-list"])
                .margin_top(12)
                .visible(false)
                .build()
        };
        let search = gtk::SearchEntry::builder()
            .placeholder_text(gettext("Enter name or email"))
            .build();
        let within = chat
            .members
            .iter()
            .chain(&chat.bots)
            .filter_map(|member| {
                Some(Pick {
                    person: Found {
                        user_id: member.user_id.clone()?,
                        name: member.display_name.clone(),
                        mail: None,
                    },
                    chat_id: None,
                })
            })
            .collect();
        let picker = Rc::new(Picker {
            context: context.clone(),
            search,
            chosen: list(),
            found: list(),
            within,
            picked: RefCell::default(),
            turn: Cell::new(0),
            form: Rc::downgrade(form),
        });
        let group = form.group("");
        group.add(&picker.search);
        group.add(&picker.chosen);
        group.add(&picker.found);
        let weak = Rc::downgrade(&picker);
        picker.search.connect_search_changed(move |_| {
            if let Some(picker) = weak.upgrade() {
                picker.look();
            }
        });
        picker
    }

    fn look(self: &Rc<Self>) {
        self.turn.set(self.turn.get() + 1);
        let turn = self.turn.get();
        let query = self.search.text().trim().to_owned();
        if query.is_empty() {
            self.found.remove_all();
            self.found.set_visible(false);
            return;
        }
        // People you chat with show at once, the directory's follow.
        self.draw_found(Vec::new(), &query, None);
        let picker = self.clone();
        glib::spawn_future_local(async move {
            let remote = picker.context.backend.find_people(&query).await;
            if picker.turn.get() == turn {
                let none = match remote {
                    Some(_) => gettext("We didn't find any matches."),
                    None => went_wrong(),
                };
                picker.draw_found(remote.unwrap_or_default(), &query, Some(&none));
            }
        });
    }

    /// `none`: what to say when there is nobody, once that is known.
    fn draw_found(self: &Rc<Self>, remote: Vec<Found>, query: &str, none: Option<&str>) {
        let mut taken = self.within.clone();
        taken.extend(self.picked.borrow().iter().cloned());
        let known = known_people(&self.context);
        let found = results(&known, remote, query, &taken, RESULT_LIMIT);
        self.found.remove_all();
        self.found.set_visible(!found.is_empty() || none.is_some());
        if let Some(none) = none.filter(|_| found.is_empty()) {
            let none = gtk::Label::builder()
                .label(none)
                .margin_top(12)
                .margin_bottom(12)
                .css_classes(["dimmed"])
                .build();
            self.found.append(
                &gtk::ListBoxRow::builder()
                    .child(&none)
                    .activatable(false)
                    .build(),
            );
        }
        for pick in found {
            let row = self.row(&pick);
            row.set_activatable(true);
            row.add_suffix(&gtk::Image::from_icon_name("list-add-symbolic"));
            let weak = Rc::downgrade(self);
            row.connect_activated(move |_| {
                if let Some(picker) = weak.upgrade() {
                    picker.picked.borrow_mut().push(pick.clone());
                    picker.search.set_text("");
                    picker.look();
                    picker.draw_chosen();
                    picker.search.grab_focus();
                }
            });
            self.found.append(&row);
        }
    }

    fn row(&self, pick: &Pick) -> adw::ActionRow {
        let row = adw::ActionRow::builder()
            .title(glib::markup_escape_text(&pick.person.name))
            .subtitle(glib::markup_escape_text(
                pick.person.mail.as_deref().unwrap_or_default(),
            ))
            .build();
        row.add_prefix(
            &self
                .context
                .avatar(Some(&pick.person.user_id), &pick.person.name, 32),
        );
        row
    }

    fn draw_chosen(self: &Rc<Self>) {
        self.chosen.remove_all();
        let picked = self.picked.borrow().clone();
        self.chosen.set_visible(!picked.is_empty());
        for pick in picked {
            let row = self.row(&pick);
            let remove = gtk::Button::builder()
                .icon_name("window-close-symbolic")
                .tooltip_text(tr!("Remove {name}", name = pick.person.name))
                .valign(gtk::Align::Center)
                .css_classes(["flat", "circular"])
                .build();
            let weak = Rc::downgrade(self);
            remove.connect_clicked(move |_| {
                if let Some(picker) = weak.upgrade() {
                    picker
                        .picked
                        .borrow_mut()
                        .retain(|other| other.person.user_id != pick.person.user_id);
                    picker.draw_chosen();
                    picker.look();
                    picker.search.grab_focus();
                }
            });
            row.add_suffix(&remove);
            self.chosen.append(&row);
        }
        if let Some(form) = self.form.upgrade() {
            form.check();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn person(id: &str) -> MemberRecord {
        MemberRecord {
            user_id: Some(id.to_owned()),
            display_name: id.to_uppercase(),
        }
    }

    fn chat(kind: &str, people: &[&str]) -> ChatRecord {
        ChatRecord {
            id: "19:chat@thread.v2".to_owned(),
            kind: kind.to_owned(),
            members: people.iter().map(|id| person(id)).collect(),
            ..ChatRecord::default()
        }
    }

    #[test]
    fn a_group_of_three_can_shrink_and_one_of_two_only_grow() {
        let may = rights(&chat("group", &["me", "ann", "bo"]), Some("me"));
        assert!(may.group && may.add && may.edit && may.remove && !may.one_on_one);
        let may = rights(&chat("group", &["me", "ann"]), Some("me"));
        assert!(may.group && may.add && may.edit && !may.remove);
    }

    #[test]
    fn a_meeting_chat_keeps_its_name_and_picture() {
        let may = rights(&chat("meeting", &["me", "ann", "bo"]), Some("me"));
        assert!(may.group && may.add && may.remove && !may.edit);
    }

    #[test]
    fn who_is_not_in_the_chat_only_sees_its_people() {
        for me in [Some("eve"), None] {
            let may = rights(&chat("group", &["me", "ann", "bo"]), me);
            assert_eq!(
                may,
                Rights {
                    group: true,
                    ..Rights::default()
                }
            );
        }
    }

    #[test]
    fn a_chat_of_two_becomes_a_new_group() {
        let two = chat("oneOnOne", &["me", "ann"]);
        let may = rights(&two, Some("me"));
        assert!(may.one_on_one && may.add && !may.group && !may.remove && !may.edit);
        let picked = [Pick {
            person: Found {
                user_id: "bo".to_owned(),
                name: "BO".to_owned(),
                mail: None,
            },
            chat_id: None,
        }];
        let people = new_group(&two, Some("me"), &picked);
        let ids: Vec<&str> = people.iter().map(|one| one.user_id.as_str()).collect();
        assert_eq!(ids, ["ann", "bo"]);
    }

    #[test]
    fn your_notes_have_no_people_to_add() {
        let mut notes = chat("oneOnOne", &["me"]);
        notes.id = "48:notes".to_owned();
        let may = rights(&notes, Some("me"));
        assert!(!may.one_on_one && !may.group && !may.add);
    }

    #[test]
    fn a_group_name_follows_the_rules_of_teams() {
        assert_eq!(name_problem(""), None);
        assert_eq!(name_problem("Release 1.4"), None);
        assert!(name_problem("Release: 1.4").is_some());
        assert!(name_problem(&"x".repeat(251)).is_some());
    }

    #[test]
    fn the_leave_question_counts_the_others() {
        assert!(leave_text(4).starts_with("The 3 other members see"));
        assert!(leave_text(2).starts_with("The other member sees"));
    }
}
