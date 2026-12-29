//! Activity, as Teams' Activity: mentions, replies, reactions, missed calls and the rest, newest
//! first. The feed is the one Teams keeps for the account; teams-core syncs and stores it.
//! Picking an item opens where it happened and marks it read.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use chatsvc::{ActivityItem, ActivitySnapshot};
use chrono::{DateTime, Local, Utc};
use gtk::pango;

use super::Ctx;
use crate::backend::Command;
use crate::format::{self, Clock};
use crate::i18n::{gettext, pgettext, tr, trn};

/// A picked item: the conversation and, when known, the message to show.
type OpenHandler = Box<dyn Fn(&str, Option<&str>)>;
type CountHandler = Box<dyn Fn(u32)>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Mention,
    Reply,
    Reaction,
    MissedCall,
    Call,
    Posted,
    Team,
    App,
    Other,
}

/// Teams' activity types, read as Rusty Teams reads them (app-state's `activity::server`).
pub fn kind_of(item: &ActivityItem) -> Kind {
    match item.activity_type.as_str() {
        "mention"
        | "mentionInChat"
        | "mentionInCommunity"
        | "mentionInSubCommunity"
        | "communityMention" => Kind::Mention,
        "reply" | "replyToReply" | "replyInChat" | "communityReply" | "communityReplyToReply" => {
            Kind::Reply
        }
        "reaction"
        | "reactionInChat"
        | "like"
        | "likeInChat"
        | "reactionInCommunity"
        | "reactionInSubCommunity" => Kind::Reaction,
        "call" if item.activity_subtype == "missedCall" => Kind::MissedCall,
        "call" | "voicemail" | "callOrMeetup" => Kind::Call,
        "follow" => Kind::Posted,
        "teamMembershipChange" => Kind::Team,
        "msGraph" | "thirdParty" => Kind::App,
        _ => Kind::Other,
    }
}

/// What happened, in Teams' words (as Rusty Teams' activity panel writes them).
pub fn headline(item: &ActivityItem) -> String {
    let known = match item.source_user_name.trim() {
        "" => item.source_app_name.clone(),
        name => Some(name.to_owned()),
    };
    let actor = known.clone().unwrap_or_else(|| gettext("Someone"));
    // Translators: stands for an unknown caller after other words, as in "Missed call from
    // Someone": write it as it is written inside a sentence.
    let caller = || known.unwrap_or_else(|| pgettext("inside a sentence", "Someone"));
    // How many people {names} is, for the verb.
    let people = item.count.max(1);
    let names = match item.count {
        0 | 1 => actor.clone(),
        count => trn!(
            "{actor} and {n} other",
            "{actor} and {n} others",
            count - 1,
            actor = actor,
            n = count - 1,
        ),
    };
    match (kind_of(item), item.activity_subtype.as_str()) {
        (Kind::Mention, _) => trn!(
            "{names} mentioned you",
            "{names} mentioned you",
            people,
            names = names,
        ),
        (Kind::Reply, _) if item.activity_type == "replyInChat" => {
            trn!(
                "{names} replied to your message",
                "{names} replied to your message",
                people,
                names = names,
            )
        }
        (Kind::Reply, _) => trn!(
            "{names} replied to your post",
            "{names} replied to your post",
            people,
            names = names,
        ),
        (Kind::Reaction, _) => trn!(
            "{names} reacted to your message",
            "{names} reacted to your message",
            people,
            names = names,
        ),
        (Kind::MissedCall, _) => tr!("Missed call from {actor}", actor = caller()),
        (Kind::Call, "voicemail") => tr!("Voicemail from {actor}", actor = caller()),
        (Kind::Call, "missedMeetingNudge") => {
            tr!("{actor} asked you to join a meeting", actor = actor)
        }
        (Kind::Posted, "channelReplyMessage") => {
            trn!("{names} replied", "{names} replied", people, names = names,)
        }
        (Kind::Posted, _) => trn!(
            "{names} posted a new message",
            "{names} posted a new message",
            people,
            names = names,
        ),
        (Kind::Team, _) => tr!("{actor} added you to a team", actor = actor),
        _ => actor,
    }
}

/// The icon beside an item without a person to show.
fn icon_of(kind: Kind) -> &'static str {
    match kind {
        Kind::MissedCall | Kind::Call => "call-missed-symbolic",
        Kind::Team => "system-users-symbolic",
        Kind::App => "application-x-executable-symbolic",
        _ => "preferences-system-notifications-symbolic",
    }
}

/// The preview under the headline: a reaction starts with its emoji.
fn preview_of(item: &ActivityItem) -> String {
    let preview = format::one_line(&item.preview);
    match kind_of(item) {
        Kind::Reaction => match chatsvc::reaction_glyph_for_key(&item.activity_subtype) {
            Some(glyph) if preview.is_empty() => glyph.to_owned(),
            Some(glyph) => format!("{glyph} {preview}"),
            None => preview,
        },
        _ => preview,
    }
}

pub struct Activity {
    pub widget: gtk::Box,
    context: Ctx,
    list: gtk::ListBox,
    mark_all: gtk::Button,
    items: RefCell<Vec<ActivityItem>>,
    on_open: RefCell<Option<OpenHandler>>,
    on_count: RefCell<Option<CountHandler>>,
}

impl Activity {
    pub fn new(context: Ctx) -> Rc<Activity> {
        let list = gtk::ListBox::builder()
            .css_classes(["navigation-sidebar"])
            .build();
        list.update_property(&[gtk::accessible::Property::Label(&gettext("Activity"))]);
        list.set_placeholder(Some(
            &adw::StatusPage::builder()
                .icon_name("preferences-system-notifications-symbolic")
                .title(gettext("No Activity"))
                .description(gettext("Mentions, replies and reactions show up here"))
                .css_classes(["compact"])
                .build(),
        ));
        let mark_all = gtk::Button::builder()
            .label(gettext("Mark All as Read"))
            .halign(gtk::Align::End)
            .margin_end(6)
            .margin_top(6)
            .css_classes(["flat"])
            .build();
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&list)
            .build();
        // As in the conversation: the view does not chase the focus when rows are rebuilt.
        if let Some(viewport) = scroller.child().and_downcast::<gtk::Viewport>() {
            viewport.set_scroll_to_focus(false);
        }
        let widget = gtk::Box::new(gtk::Orientation::Vertical, 0);
        widget.append(&mark_all);
        widget.append(&scroller);
        let activity = Rc::new(Activity {
            widget,
            context,
            list,
            mark_all,
            items: RefCell::default(),
            on_open: RefCell::default(),
            on_count: RefCell::default(),
        });
        let weak = Rc::downgrade(&activity);
        activity.list.connect_row_activated(move |_, row| {
            if let Some(activity) = weak.upgrade() {
                activity.open(row.index());
            }
        });
        let weak = Rc::downgrade(&activity);
        activity.mark_all.connect_clicked(move |_| {
            if let Some(activity) = weak.upgrade() {
                activity.context.backend.send(Command::MarkAllActivityRead);
            }
        });
        activity.reload();
        activity
    }

    pub fn connect_open(&self, handler: impl Fn(&str, Option<&str>) + 'static) {
        *self.on_open.borrow_mut() = Some(Box::new(handler));
    }

    /// The number of new items, for the tab's badge (Teams' bell count).
    pub fn connect_count(&self, handler: impl Fn(u32) + 'static) {
        *self.on_count.borrow_mut() = Some(Box::new(handler));
        self.reload();
    }

    /// Reads the stored feed again and redraws it.
    pub fn reload(&self) {
        let snapshot =
            teams_core::stored_activity_feed(&self.context.backend.store).unwrap_or_default();
        let mut items = snapshot.items.clone();
        items.sort_by_key(|item| std::cmp::Reverse(item.timestamp_ms));
        // Opening an item marks it read, which rebuilds the rows: the focus stays in its place.
        let focused = self
            .list
            .focus_child()
            .and_downcast::<gtk::ListBoxRow>()
            .map(|row| row.index());
        if focused.is_some()
            && let Some(root) = self.list.root()
        {
            root.set_focus(None::<&gtk::Widget>);
        }
        self.list.remove_all();
        for item in &items {
            self.list.append(&self.row(item, !snapshot.is_read(item)));
        }
        if let Some(row) = focused.and_then(|index| self.list.row_at_index(index)) {
            row.grab_focus();
        }
        let unread = items.iter().filter(|item| !snapshot.is_read(item)).count();
        self.mark_all.set_visible(unread > 0);
        let new = items
            .iter()
            .filter(|item| snapshot.counts_for_bell(item))
            .count();
        if let Some(handler) = self.on_count.borrow().as_ref() {
            handler(new as u32);
        }
        *self.items.borrow_mut() = items;
    }

    fn open(&self, index: i32) {
        let item = self.items.borrow().get(index as usize).cloned();
        let Some(item) = item else {
            return;
        };
        let snapshot: ActivitySnapshot =
            teams_core::stored_activity_feed(&self.context.backend.store).unwrap_or_default();
        if !snapshot.is_read(&item) {
            self.context
                .backend
                .send(Command::MarkActivityRead(item.message_id.clone()));
        }
        if item.source_thread_id.is_empty() {
            return;
        }
        if let Some(handler) = self.on_open.borrow().as_ref() {
            handler(&item.source_thread_id, item.source_message_id.as_deref());
        }
    }

    fn row(&self, item: &ActivityItem, unread: bool) -> gtk::ListBoxRow {
        let kind = kind_of(item);
        let leading: gtk::Widget = match (&item.source_user_id, item.source_user_name.trim()) {
            (Some(user_id), name) if !name.is_empty() => {
                self.context.avatar(Some(user_id), name, 32).upcast()
            }
            _ => gtk::Image::builder()
                .icon_name(icon_of(kind))
                .pixel_size(16)
                .width_request(32)
                .build()
                .upcast(),
        };
        leading.set_valign(gtk::Align::Start);
        let headline = gtk::Label::builder()
            .label(headline(item))
            .xalign(0.0)
            .hexpand(true)
            .wrap(true)
            .wrap_mode(pango::WrapMode::WordChar)
            .css_classes(if unread { vec!["heading"] } else { Vec::new() })
            .build();
        let at = DateTime::<Utc>::from_timestamp_millis(item.timestamp_ms).unwrap_or_else(Utc::now);
        let time = gtk::Label::builder()
            .label(format::list_time(at, Local::now(), Clock::current()))
            .valign(gtk::Align::Start)
            .css_classes(["caption", "dimmed", "numeric"])
            .build();
        let top = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        top.append(&headline);
        top.append(&time);
        let text = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(2)
            .hexpand(true)
            .build();
        text.append(&top);
        if let Some(place) = item
            .thread_topic
            .as_deref()
            .filter(|topic| !topic.trim().is_empty())
        {
            text.append(
                &gtk::Label::builder()
                    .label(place)
                    .xalign(0.0)
                    .ellipsize(pango::EllipsizeMode::End)
                    .css_classes(["caption", "dimmed"])
                    .build(),
            );
        }
        let preview = preview_of(item);
        if !preview.is_empty() {
            text.append(
                &gtk::Label::builder()
                    .label(&preview)
                    .xalign(0.0)
                    .wrap(true)
                    .wrap_mode(pango::WrapMode::WordChar)
                    .lines(2)
                    .ellipsize(pango::EllipsizeMode::End)
                    .css_classes(["dimmed"])
                    .build(),
            );
        }
        let content = gtk::Box::builder()
            .spacing(12)
            .margin_top(6)
            .margin_bottom(6)
            .build();
        content.append(&leading);
        content.append(&text);
        let row = gtk::ListBoxRow::builder().child(&content).build();
        if unread {
            row.update_property(&[gtk::accessible::Property::Description(&gettext("Unread"))]);
        }
        row
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(activity_type: &str, subtype: &str, count: u32) -> ActivityItem {
        ActivityItem {
            message_id: "1".into(),
            activity_id: "1".into(),
            activity_type: activity_type.into(),
            activity_subtype: subtype.into(),
            source_thread_id: "19:chat".into(),
            source_message_id: Some("2".into()),
            source_reply_chain_id: None,
            source_user_id: Some("8:orgid:ana".into()),
            source_user_name: "Ana Costa".into(),
            source_app_name: None,
            preview: "Lunch?".into(),
            preview_template: String::new(),
            thread_topic: None,
            thread_type: None,
            count,
            timestamp_ms: 0,
            version_ms: 0,
            read_flag: false,
            tap_url: None,
            meeting_thread_id: None,
            template_parameters: Default::default(),
            event_start_ms: None,
            event_end_ms: None,
        }
    }

    #[test]
    fn headlines_name_who_did_what() {
        assert_eq!(
            headline(&item("mentionInChat", "person", 1)),
            "Ana Costa mentioned you"
        );
        assert_eq!(
            headline(&item("replyInChat", "", 1)),
            "Ana Costa replied to your message"
        );
        assert_eq!(
            headline(&item("reactionInChat", "like", 3)),
            "Ana Costa and 2 others reacted to your message"
        );
        assert_eq!(
            headline(&item("call", "missedCall", 1)),
            "Missed call from Ana Costa"
        );
        let nameless = |activity_type, subtype| ActivityItem {
            source_user_name: String::new(),
            ..item(activity_type, subtype, 1)
        };
        assert_eq!(
            headline(&nameless("replyInChat", "")),
            "Someone replied to your message"
        );
        assert_eq!(
            headline(&nameless("call", "missedCall")),
            "Missed call from Someone"
        );
    }

    #[test]
    fn a_reaction_previews_with_its_emoji() {
        assert_eq!(
            preview_of(&item("reactionInChat", "like", 1)),
            "\u{1F44D} Lunch?"
        );
    }
}
