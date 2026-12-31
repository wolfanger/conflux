//! New chat, as in Teams and Rusty Teams' `crates/app/src/views/new_chat.rs`: pick people in
//! "To:" (from your chats, or your organization's directory as you type), name a group if you
//! like, and type the first message; the chat is made when it is sent. One person you already
//! have a chat with gets the message in that chat.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::{gdk, glib};

use super::Ctx;
use super::composer::{Composer, Outgoing};
use crate::backend::{Command, Found};
use crate::i18n::{gettext, tr};

pub(super) const SEARCH_DEBOUNCE: Duration = Duration::from_millis(200);
const SUGGESTED_LIMIT: usize = 6;
pub(super) const RESULT_LIMIT: usize = 8;

/// Someone you can pick, and your 1:1 chat with them when there is one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pick {
    pub person: Found,
    pub chat_id: Option<String>,
}

/// People from your 1:1 chats, newest first.
pub(super) fn known_people(context: &Ctx) -> Vec<Pick> {
    let backend = &context.backend;
    let chats = backend.store.recent_chats(500).unwrap_or_default();
    crate::calls::transfer_candidates(&chats, backend.me().as_deref(), None)
        .into_iter()
        .filter_map(|candidate| {
            Some(Pick {
                person: Found {
                    user_id: candidate.person.user_id()?.to_owned(),
                    name: candidate.person.name,
                    mail: None,
                },
                chat_id: Some(candidate.chat_id),
            })
        })
        .collect()
}

/// Known people that match first, then the directory's, without duplicates or anyone picked.
pub fn results(
    known: &[Pick],
    remote: Vec<Found>,
    query: &str,
    picked: &[Pick],
    limit: usize,
) -> Vec<Pick> {
    let needle = query.trim().to_lowercase();
    let free = |user_id: &str| picked.iter().all(|pick| pick.person.user_id != user_id);
    let mut list: Vec<Pick> = known
        .iter()
        .filter(|pick| needle.is_empty() || pick.person.name.to_lowercase().contains(&needle))
        .filter(|pick| free(&pick.person.user_id))
        .cloned()
        .collect();
    for person in remote {
        match list
            .iter_mut()
            .find(|pick| pick.person.user_id == person.user_id)
        {
            // The directory knows the address: keep it with the chat.
            Some(pick) => {
                if pick.person.mail.is_none() {
                    pick.person.mail = person.mail;
                }
            }
            // Found by address: still your chat with them when you have one.
            None if free(&person.user_id) => list.push(Pick {
                chat_id: known
                    .iter()
                    .find(|pick| pick.person.user_id == person.user_id)
                    .and_then(|pick| pick.chat_id.clone()),
                person,
            }),
            None => {}
        }
    }
    list.truncate(limit);
    list
}

/// "Message Ann" for one person or a named group, else "Type a message", as Teams writes it.
pub fn placeholder(picked: &[Pick], topic: &str) -> String {
    match (picked, topic.trim()) {
        ([one], _) => tr!("Message {name}", name = one.person.name),
        (_, "") => gettext("Type a message"),
        (_, name) => tr!("Message {name}", name = name),
    }
}

type OpenChat = Box<dyn Fn(&str)>;

pub struct NewChat {
    pub widget: gtk::Box,
    context: Ctx,
    chips: gtk::Box,
    entry: gtk::Entry,
    topic: gtk::Entry,
    list: gtk::ListBox,
    list_title: gtk::Label,
    body: gtk::Stack,
    pub composer: Rc<Composer>,
    known: RefCell<Vec<Pick>>,
    picked: RefCell<Vec<Pick>>,
    shown: RefCell<Vec<Pick>>,
    search: Cell<u64>,
    open_chat: RefCell<Option<OpenChat>>,
}

impl NewChat {
    pub fn new(context: Ctx) -> Rc<NewChat> {
        let chips = gtk::Box::builder().spacing(6).build();
        let entry = gtk::Entry::builder()
            .placeholder_text(gettext("Enter name or email"))
            .hexpand(true)
            .css_classes(["flat"])
            .build();
        entry.update_property(&[gtk::accessible::Property::Label(&gettext("To"))]);
        let to = gtk::Box::builder()
            .spacing(6)
            .css_classes(["card", "new-chat-to"])
            .build();
        to.append(
            &gtk::Label::builder()
                .label(gettext("To:"))
                .css_classes(["dimmed"])
                .build(),
        );
        to.append(&chips);
        to.append(&entry);
        let topic = gtk::Entry::builder()
            .placeholder_text(gettext("Group name (optional)"))
            .visible(false)
            .build();
        let list_title = gtk::Label::builder()
            .xalign(0.0)
            .css_classes(["heading"])
            .build();
        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["boxed-list"])
            .build();
        let results_page = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .build();
        results_page.append(&list_title);
        results_page.append(&list);
        let start_page = adw::StatusPage::builder()
            .icon_name("chat-message-new-symbolic")
            .title(gettext("New Conversation"))
            .description(gettext("Type your first message below"))
            .build();
        let body = gtk::Stack::builder().vexpand(true).build();
        body.add_named(
            &gtk::ScrolledWindow::builder()
                .hscrollbar_policy(gtk::PolicyType::Never)
                .child(&results_page)
                .build(),
            Some("results"),
        );
        body.add_named(&start_page, Some("start"));
        let top = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(12)
            .margin_top(12)
            .margin_start(12)
            .margin_end(12)
            .vexpand(true)
            .build();
        top.append(&to);
        top.append(&topic);
        top.append(&body);
        let clamp = adw::Clamp::builder()
            .maximum_size(960)
            .vexpand(true)
            .child(&top)
            .build();
        let composer = Composer::new();
        composer.install_actions();
        // The first message makes the chat; files can follow once it exists.
        composer.allow_files(false);
        let widget = gtk::Box::new(gtk::Orientation::Vertical, 0);
        widget.append(&clamp);
        widget.append(&composer.widget);

        let this = Rc::new(NewChat {
            widget,
            context,
            chips,
            entry,
            topic,
            list,
            list_title,
            body,
            composer,
            known: RefCell::default(),
            picked: RefCell::default(),
            shown: RefCell::default(),
            search: Cell::new(0),
            open_chat: RefCell::default(),
        });
        this.connect_signals();
        this.install_actions();
        this
    }

    /// Opens an existing chat (the one you already have with the person picked).
    pub fn set_open_chat(&self, open: impl Fn(&str) + 'static) {
        *self.open_chat.borrow_mut() = Some(Box::new(open));
    }

    fn connect_signals(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.entry.connect_changed(move |_| {
            if let Some(this) = weak.upgrade() {
                this.query_changed();
            }
        });
        let weak = Rc::downgrade(self);
        self.entry.connect_activate(move |entry| {
            let Some(this) = weak.upgrade() else {
                return;
            };
            // Enter adds the first person found; on an empty field it moves to the message.
            if entry.text().trim().is_empty() {
                if !this.picked.borrow().is_empty() {
                    this.composer.focus();
                }
            } else {
                // Copied out first: adding redraws the list, which needs `shown`.
                let first = this.shown.borrow().first().cloned();
                if let Some(first) = first {
                    this.add(first);
                }
            }
        });
        let keys = gtk::EventControllerKey::new();
        let weak = Rc::downgrade(self);
        keys.connect_key_pressed(move |_, key, _, _| {
            if key == gdk::Key::BackSpace
                && let Some(this) = weak.upgrade()
                && this.entry.text().is_empty()
            {
                let last = this.picked.borrow().len().checked_sub(1);
                if let Some(last) = last {
                    this.remove(last);
                    return glib::Propagation::Stop;
                }
            }
            glib::Propagation::Proceed
        });
        self.entry.add_controller(keys);
        let weak = Rc::downgrade(self);
        self.topic.connect_changed(move |_| {
            if let Some(this) = weak.upgrade() {
                this.update_placeholder();
            }
        });
        let weak = Rc::downgrade(self);
        self.composer.connect_send(move |outgoing| {
            let Some(this) = weak.upgrade() else {
                return false;
            };
            this.send(outgoing)
        });
    }

    /// A fresh page: nobody picked, suggestions from your chats.
    pub fn reset(&self) {
        *self.known.borrow_mut() = known_people(&self.context);
        self.picked.borrow_mut().clear();
        self.entry.set_text("");
        self.topic.set_text("");
        self.composer.reset();
        self.composer.set_text("");
        self.draw_chips();
        self.show_results(Vec::new());
        self.entry.grab_focus();
    }

    /// Starts with these people picked.
    pub fn start_with(&self, people: Vec<Found>) {
        let known = self.known.borrow().clone();
        for person in people {
            let mine = known
                .iter()
                .find(|pick| pick.person.user_id == person.user_id);
            self.add(Pick {
                chat_id: mine.and_then(|pick| pick.chat_id.clone()),
                person,
            });
        }
    }

    fn query_changed(self: &Rc<Self>) {
        let query = self.entry.text().trim().to_owned();
        let request = self.search.get() + 1;
        self.search.set(request);
        let local = results(
            &self.known.borrow(),
            Vec::new(),
            &query,
            &self.picked.borrow(),
            RESULT_LIMIT,
        );
        self.show_results(local);
        if query.is_empty() {
            return;
        }
        let weak = Rc::downgrade(self);
        glib::timeout_add_local_once(SEARCH_DEBOUNCE, move || {
            let Some(this) = weak.upgrade() else {
                return;
            };
            if this.search.get() != request {
                return;
            }
            glib::spawn_future_local(async move {
                let found = this.context.backend.search_people(&query).await;
                if this.search.get() != request {
                    return;
                }
                let merged = results(
                    &this.known.borrow(),
                    found,
                    &query,
                    &this.picked.borrow(),
                    RESULT_LIMIT,
                );
                this.show_results(merged);
            });
        });
    }

    fn show_results(&self, list: Vec<Pick>) {
        let query = self.entry.text();
        let searching = !query.trim().is_empty();
        let list = if searching {
            list
        } else {
            results(
                &self.known.borrow(),
                Vec::new(),
                "",
                &self.picked.borrow(),
                SUGGESTED_LIMIT,
            )
        };
        self.list_title.set_label(&if searching {
            gettext("People")
        } else {
            gettext("Suggested")
        });
        while let Some(child) = self.list.first_child() {
            self.list.remove(&child);
        }
        for pick in &list {
            let row = adw::ActionRow::builder()
                .title(&pick.person.name)
                .subtitle(pick.person.mail.clone().unwrap_or_default())
                .use_markup(false)
                .activatable(true)
                .build();
            row.add_prefix(
                &self
                    .context
                    .avatar(Some(&pick.person.user_id), &pick.person.name, 32),
            );
            // Through an action: the rows are rebuilt as you type.
            row.set_action_name(Some("new-chat.add"));
            row.set_action_target_value(Some(&pick.person.user_id.to_variant()));
            self.list.append(&row);
        }
        self.list.set_visible(!list.is_empty());
        self.list_title.set_visible(!list.is_empty());
        if searching && list.is_empty() {
            self.list_title.set_label(&gettext("No one found"));
            self.list_title.set_visible(true);
        }
        *self.shown.borrow_mut() = list;
        let start = !searching && !self.picked.borrow().is_empty();
        self.body
            .set_visible_child_name(if start { "start" } else { "results" });
    }

    /// The `new-chat.add(user id)` action of the result rows.
    fn install_actions(self: &Rc<Self>) {
        let group = gtk::gio::SimpleActionGroup::new();
        let add = gtk::gio::SimpleAction::new("add", Some(glib::VariantTy::STRING));
        let weak = Rc::downgrade(self);
        add.connect_activate(move |_, parameter| {
            let (Some(this), Some(user_id)) = (
                weak.upgrade(),
                parameter.and_then(|value| value.get::<String>()),
            ) else {
                return;
            };
            let pick = this
                .shown
                .borrow()
                .iter()
                .find(|pick| pick.person.user_id == user_id)
                .cloned();
            if let Some(pick) = pick {
                this.add(pick);
            }
        });
        group.add_action(&add);
        let remove = gtk::gio::SimpleAction::new("remove", Some(glib::VariantTy::UINT32));
        let weak = Rc::downgrade(self);
        remove.connect_activate(move |_, parameter| {
            if let (Some(this), Some(index)) = (
                weak.upgrade(),
                parameter.and_then(|value| value.get::<u32>()),
            ) {
                this.remove(index as usize);
            }
        });
        group.add_action(&remove);
        self.widget.insert_action_group("new-chat", Some(&group));
    }

    fn add(&self, pick: Pick) {
        {
            let mut picked = self.picked.borrow_mut();
            if picked
                .iter()
                .any(|other| other.person.user_id == pick.person.user_id)
            {
                return;
            }
            picked.push(pick);
        }
        self.entry.set_text("");
        self.draw_chips();
        self.show_results(Vec::new());
        self.entry.grab_focus();
    }

    fn remove(&self, index: usize) {
        {
            let mut picked = self.picked.borrow_mut();
            if index < picked.len() {
                picked.remove(index);
            }
        }
        self.draw_chips();
        self.show_results(Vec::new());
    }

    fn draw_chips(&self) {
        while let Some(child) = self.chips.first_child() {
            self.chips.remove(&child);
        }
        let picked = self.picked.borrow().clone();
        for (index, pick) in picked.iter().enumerate() {
            let chip = gtk::Box::builder()
                .spacing(4)
                .css_classes(["person-chip"])
                .build();
            chip.append(
                &self
                    .context
                    .avatar(Some(&pick.person.user_id), &pick.person.name, 20),
            );
            chip.append(
                &gtk::Label::builder()
                    .label(&pick.person.name)
                    .max_width_chars(18)
                    .ellipsize(gtk::pango::EllipsizeMode::End)
                    .build(),
            );
            chip.append(
                &gtk::Button::builder()
                    .icon_name("window-close-symbolic")
                    .tooltip_text(tr!("Remove {name}", name = pick.person.name))
                    .action_name("new-chat.remove")
                    .action_target(&(index as u32).to_variant())
                    .css_classes(["flat", "circular"])
                    .build(),
            );
            self.chips.append(&chip);
        }
        self.topic.set_visible(picked.len() > 1);
        self.entry.set_placeholder_text(Some(&if picked.is_empty() {
            gettext("Enter name or email")
        } else {
            gettext("Add more people")
        }));
        self.update_placeholder();
    }

    fn update_placeholder(&self) {
        self.composer
            .set_placeholder(&placeholder(&self.picked.borrow(), &self.topic.text()));
    }

    /// False keeps the text in the box: nobody to send it to yet.
    fn send(&self, outgoing: Outgoing) -> bool {
        let picked = self.picked.borrow().clone();
        if picked.is_empty() || outgoing.body.is_empty() {
            self.entry.grab_focus();
            return false;
        }
        if let [one] = picked.as_slice()
            && let Some(chat_id) = &one.chat_id
        {
            self.context.backend.send(Command::Send {
                conversation_id: chat_id.clone(),
                body: outgoing.body,
                thread_root_id: None,
                quote_ids: Vec::new(),
                share_in_main: false,
                files: Vec::new(),
            });
            if let Some(open) = self.open_chat.borrow().as_ref() {
                open(chat_id);
            }
            return true;
        }
        let topic = self.topic.text().trim().to_owned();
        self.context.backend.send(Command::NewChat {
            people: picked
                .iter()
                .map(|pick| pick.person.user_id.clone())
                .collect(),
            topic: (picked.len() > 1 && !topic.is_empty()).then_some(topic),
            body: outgoing.body,
        });
        true
    }

    /// The chat could not be made: the message goes back.
    pub fn restore(&self, body: &crate::backend::Body) {
        if self.composer.text().trim().is_empty() {
            self.composer.set_body(body);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pick(id: &str, name: &str, chat: Option<&str>) -> Pick {
        Pick {
            person: Found {
                user_id: id.to_owned(),
                name: name.to_owned(),
                mail: None,
            },
            chat_id: chat.map(str::to_owned),
        }
    }

    fn found(id: &str, name: &str, mail: &str) -> Found {
        Found {
            user_id: id.to_owned(),
            name: name.to_owned(),
            mail: Some(mail.to_owned()),
        }
    }

    #[test]
    fn your_chats_come_first_and_the_directory_adds_the_rest() {
        let known = [
            pick("ann", "Ann Lee", Some("chat-ann")),
            pick("bob", "Bob Ray", Some("chat-bob")),
        ];
        let remote = vec![
            found("ann", "Ann Lee", "ann@example.com"),
            found("anna", "Anna Berg", "anna@example.com"),
        ];
        let list = results(&known, remote, "an", &[], 8);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].chat_id.as_deref(), Some("chat-ann"));
        assert_eq!(list[0].person.mail.as_deref(), Some("ann@example.com"));
        assert_eq!(
            (list[1].person.user_id.as_str(), list[1].chat_id.as_deref()),
            ("anna", None)
        );
        let chosen = [pick("anna", "Anna Berg", None)];
        let list = results(
            &known,
            vec![found("anna", "Anna Berg", "a@x")],
            "an",
            &chosen,
            8,
        );
        assert_eq!(
            list.iter()
                .map(|pick| pick.person.user_id.as_str())
                .collect::<Vec<_>>(),
            ["ann"]
        );
        assert_eq!(results(&known, Vec::new(), "", &[], 1).len(), 1);
    }

    #[test]
    fn the_placeholder_names_the_recipient() {
        let one = [pick("ann", "Ann", None)];
        let two = [pick("ann", "Ann", None), pick("bob", "Bob", None)];
        assert_eq!(placeholder(&[], ""), "Type a message");
        assert_eq!(placeholder(&one, "ignored"), "Message Ann");
        assert_eq!(placeholder(&two, " "), "Type a message");
        assert_eq!(placeholder(&two, " Crew "), "Message Crew");
    }
}
