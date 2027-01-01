pub mod activity;
mod animation;
pub mod calendar;
pub mod call;
mod chat_people;
mod composer;
mod conversation;
mod device_row;
pub mod files;
pub mod first_start;
pub mod form;
mod forward;
mod fun_picker;
mod gif_picker;
mod library;
pub mod new_chat;
mod out_of_office;
mod own_picture;
mod paste;
mod pin_bar;
mod player;
mod preferences;
mod recap;
mod reminders;
pub mod rich_text;
mod rows;
mod saved;
mod scheduled;
pub mod shortcuts;
mod sidebar;
mod status;
mod sticker_editor;
mod sticker_picker;
mod teams;
mod thread;
pub mod voice;
pub mod window;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use gtk::{gdk, gio, glib};

use crate::backend::{Backend, Command};
use crate::i18n::gettext;

/// An open chat or channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub channel: bool,
    /// One post of the channel and its replies, where messages go as replies: a channel
    /// meeting's chat beside the call.
    pub thread_root: Option<String>,
}

impl Target {
    /// What unsent text belongs to: the conversation, or one thread of it.
    pub fn key(&self) -> String {
        thread_key(&self.id, self.thread_root.as_deref())
    }
}

/// Whether this is the key of a thread and not of a whole conversation.
pub fn is_thread_key(key: &str) -> bool {
    key.contains(";messageid=")
}

pub fn thread_key(conversation_id: &str, root: Option<&str>) -> String {
    match root {
        Some(root) => format!("{conversation_id};messageid={root}"),
        None => conversation_id.to_owned(),
    }
}

/// Shared by every view: the backend and the avatar pictures read from the cache.
pub struct Context {
    pub backend: Backend,
    avatars: RefCell<HashMap<String, Option<gdk::Texture>>>,
    requested: RefCell<HashSet<String>>,
    pending: RefCell<Vec<String>>,
    /// Shown with initials until the person's picture arrives, by user id.
    waiting: RefCell<Vec<(String, glib::WeakRef<adw::Avatar>)>>,
    /// Downloads of shared files, by link.
    pub downloads: files::Downloads,
    clips: files::Clips,
    /// Saves of Teams' Read receipts setting, one at a time across Preferences windows.
    read_receipts: preferences::ReadReceipts,
    /// Chats marked as unread here: they stay so while open, until you open them again or write.
    kept_unread: RefCell<HashSet<String>>,
    /// The open organization is one where you are a guest: your mailbox, and so your automatic
    /// replies, belong to the home organization.
    pub guest_org: bool,
    /// Channels whose notifications are being changed, with the new choice.
    channel_changes: RefCell<HashMap<String, store::ChannelNotifications>>,
}

/// The app's own chat icon.
fn chat_icon() -> String {
    format!("{}-chat-symbolic", crate::APP_ID)
}

/// The button of the main menu, the same in every header bar that has it.
fn menu_button(menu: &gio::Menu) -> gtk::MenuButton {
    gtk::MenuButton::builder()
        .icon_name("open-menu-symbolic")
        .menu_model(menu)
        .tooltip_text(gettext("Main Menu"))
        .primary(true)
        .build()
}

pub type Ctx = Rc<Context>;

impl Context {
    pub fn new(backend: Backend, guest_org: bool) -> Ctx {
        Rc::new(Context {
            backend,
            avatars: RefCell::default(),
            requested: RefCell::default(),
            pending: RefCell::default(),
            waiting: RefCell::default(),
            downloads: files::Downloads::default(),
            clips: files::Clips::default(),
            read_receipts: preferences::ReadReceipts::default(),
            kept_unread: RefCell::default(),
            guest_org,
            channel_changes: RefCell::default(),
        })
    }

    pub fn me(&self) -> Option<String> {
        self.backend.me()
    }

    fn keep_unread(&self, chat_id: &str) {
        self.kept_unread.borrow_mut().insert(chat_id.to_owned());
    }

    fn stop_keeping_unread(&self, chat_id: &str) {
        self.kept_unread.borrow_mut().remove(chat_id);
    }

    /// Seeing the chat does not mark it as read.
    fn keeps_unread(&self, chat_id: &str) -> bool {
        self.kept_unread.borrow().contains(chat_id)
    }

    /// Forget cached pictures after the backend stored new ones.
    pub fn avatars_changed(self: &Rc<Self>) {
        self.avatars.borrow_mut().clear();
        // What is not redrawn for it, as the people in a call.
        let waiting = self.waiting.take();
        for (user_id, avatar) in waiting {
            let Some(shown) = avatar.upgrade() else {
                continue;
            };
            match self.texture(&user_id) {
                // One can have got another picture meanwhile, as in Change Picture.
                Some(_) if shown.custom_image().is_some() => {}
                Some(texture) => shown.set_custom_image(Some(&texture)),
                None => self.waiting.borrow_mut().push((user_id, avatar)),
            }
        }
    }

    fn texture(self: &Rc<Self>, user_id: &str) -> Option<gdk::Texture> {
        if let Some(cached) = self.avatars.borrow().get(user_id) {
            return cached.clone();
        }
        let record = self.backend.store.avatar(user_id).ok().flatten();
        let texture = record
            .as_ref()
            .and_then(|record| record.bytes.as_ref())
            .and_then(|bytes| gdk::Texture::from_bytes(&glib::Bytes::from(bytes)).ok());
        if record.is_none() && !self.backend.demo {
            self.request(user_id);
        }
        self.avatars
            .borrow_mut()
            .insert(user_id.to_owned(), texture.clone());
        texture
    }

    /// Collects missing pictures and asks the backend for them once per main loop turn.
    fn request(self: &Rc<Self>, user_id: &str) {
        if !self.requested.borrow_mut().insert(user_id.to_owned()) {
            return;
        }
        let first = self.pending.borrow().is_empty();
        self.pending.borrow_mut().push(user_id.to_owned());
        if first {
            let context = Rc::downgrade(self);
            glib::idle_add_local_once(move || {
                if let Some(context) = context.upgrade() {
                    let ids = std::mem::take(&mut *context.pending.borrow_mut());
                    context.backend.send(Command::FetchAvatars(ids));
                }
            });
        }
    }

    pub fn avatar(self: &Rc<Self>, user_id: Option<&str>, name: &str, size: i32) -> adw::Avatar {
        let avatar = adw::Avatar::new(size, Some(name), true);
        if let Some(id) = user_id {
            match self.texture(id) {
                Some(texture) => avatar.set_custom_image(Some(&texture)),
                None => {
                    let mut waiting = self.waiting.borrow_mut();
                    waiting.retain(|(_, avatar)| avatar.upgrade().is_some());
                    waiting.push((id.to_owned(), glib::object::ObjectExt::downgrade(&avatar)));
                }
            }
        }
        avatar
    }
}

/// Replaces `old` with `new` in `model`, touching only the changed middle: the common prefix and
/// suffix keep their rows (and the widgets bound to them). Returns the lengths of both.
pub fn splice_diff<T: PartialEq + Clone + 'static>(
    model: &gio::ListStore,
    old: &mut Vec<T>,
    new: Vec<T>,
) -> (usize, usize) {
    let prefix = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let max_suffix = old.len().min(new.len()) - prefix;
    let suffix = old
        .iter()
        .rev()
        .zip(new.iter().rev())
        .take(max_suffix)
        .take_while(|(a, b)| a == b)
        .count();
    let removed = old.len() - prefix - suffix;
    let added: Vec<glib::BoxedAnyObject> = new[prefix..new.len() - suffix]
        .iter()
        .cloned()
        .map(glib::BoxedAnyObject::new)
        .collect();
    if removed > 0 || !added.is_empty() {
        model.splice(prefix as u32, removed as u32, &added);
    }
    *old = new;
    (prefix, suffix)
}

/// The icons in the source tree, for running from it (`cargo run`) before they are installed.
pub const SOURCE_ICONS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/data/icons");

pub fn load_css() {
    let provider = gtk::CssProvider::new();
    provider.load_from_string(include_str!("../style.css"));
    if let Some(display) = gdk::Display::default() {
        gtk::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        // Running from the source tree: the app icon is not installed yet.
        if std::path::Path::new(SOURCE_ICONS).exists() {
            gtk::IconTheme::for_display(&display).add_search_path(SOURCE_ICONS);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gtk::prelude::*;

    fn items(model: &gio::ListStore) -> Vec<i32> {
        (0..model.n_items())
            .map(|index| {
                *model
                    .item(index)
                    .and_downcast::<glib::BoxedAnyObject>()
                    .unwrap()
                    .borrow::<i32>()
            })
            .collect()
    }

    #[test]
    fn a_thread_and_its_conversation_keep_their_drafts_apart() {
        let thread = thread_key("19:a@thread.tacv2", Some("1700"));
        assert!(is_thread_key(&thread));
        assert!(!is_thread_key(&thread_key("19:a@thread.tacv2", None)));
    }

    #[test]
    fn splice_diff_matches_the_new_list() {
        let cases: Vec<(Vec<i32>, Vec<i32>)> = vec![
            (vec![], vec![1, 2, 3]),
            (vec![1, 2, 3], vec![1, 2, 3, 4]),
            (vec![1, 2, 3, 4], vec![4, 1, 2, 3]),
            (vec![1, 2, 3], vec![]),
            (vec![1, 1, 1], vec![1, 1]),
            (vec![1, 2, 3], vec![1, 9, 3]),
        ];
        for (before, after) in cases {
            let model = gio::ListStore::new::<glib::BoxedAnyObject>();
            let mut old = Vec::new();
            splice_diff(&model, &mut old, before.clone());
            splice_diff(&model, &mut old, after.clone());
            assert_eq!(items(&model), after, "{before:?} -> {after:?}");
            assert_eq!(old, after);
        }
    }
}
