//! Notifications in a channel's menu, as Rusty Teams' `notifications_submenu`: what Teams, and with
//! it this app, tells you about the channel's posts. Mentions of you always arrive.

use adw::prelude::*;
use gtk::{gio, glib};
use store::{ChannelNotificationLevel, ChannelNotifications};

use super::super::Ctx;
use crate::i18n::gettext;

/// The actions live on the channel's row, so each channel has its own marks.
const GROUP: &str = "channel";

pub fn model() -> gio::Menu {
    let levels = gio::Menu::new();
    for (label, level) in [
        (
            gettext("Banner and Activity"),
            ChannelNotificationLevel::BannerAndFeed,
        ),
        (gettext("Activity Only"), ChannelNotificationLevel::Feed),
        (
            crate::i18n::pgettext("channel notifications", "Off"),
            ChannelNotificationLevel::Off,
        ),
    ] {
        let item = gio::MenuItem::new(Some(&label), None);
        item.set_action_and_target_value(Some("channel.notify"), Some(&level.key().to_variant()));
        levels.append_item(&item);
    }
    let replies = gio::Menu::new();
    replies.append(
        Some(&gettext("Include Thread Replies")),
        Some("channel.notify-replies"),
    );
    let choices = gio::Menu::new();
    choices.append_section(None, &levels);
    choices.append_section(None, &replies);
    let menu = gio::Menu::new();
    menu.append_submenu(Some(&gettext("Channel Notifications")), &choices);
    menu
}

/// What a click asks for: without notifications there are none for replies either.
fn with_level(now: ChannelNotifications, level: ChannelNotificationLevel) -> ChannelNotifications {
    ChannelNotifications {
        level,
        include_replies: now.include_replies && level != ChannelNotificationLevel::Off,
    }
}

pub fn install(context: &Ctx, row: &gtk::ListBoxRow, channel_id: &str) {
    // As it is now, not as the list last read it; the row can be new while a change is saved.
    let changing = context.channel_changes.borrow().get(channel_id).copied();
    let now = changing.unwrap_or_else(|| {
        let notice = context.backend.store.channel_notice(channel_id);
        notice.ok().flatten().unwrap_or_default().0
    });
    let level = gio::SimpleAction::new_stateful(
        "notify",
        Some(glib::VariantTy::STRING),
        &now.level.key().to_variant(),
    );
    let replies =
        gio::SimpleAction::new_stateful("notify-replies", None, &now.include_replies.to_variant());
    let show = {
        let (level, replies) = (level.downgrade(), replies.downgrade());
        move |shown: ChannelNotifications, busy: bool| {
            let (Some(level), Some(replies)) = (level.upgrade(), replies.upgrade()) else {
                return;
            };
            level.set_state(&shown.level.key().to_variant());
            replies.set_state(&shown.include_replies.to_variant());
            // One change at a time: they would overtake each other.
            level.set_enabled(!busy);
            replies.set_enabled(!busy && shown.level != ChannelNotificationLevel::Off);
        }
    };
    show(now, false);
    let current = std::rc::Rc::new(std::cell::Cell::new(now));
    let change = {
        let (context, id, near) = (context.clone(), channel_id.to_owned(), row.downgrade());
        let current = current.clone();
        move |wanted: ChannelNotifications| {
            let before = current.get();
            let busy = context.channel_changes.borrow().contains_key(&id);
            if wanted == before || busy {
                return;
            }
            context
                .channel_changes
                .borrow_mut()
                .insert(id.clone(), wanted);
            show(wanted, true);
            // The list: its rows are made anew when it changes.
            let near = near.upgrade().and_then(|row| row.parent());
            let (context, id) = (context.clone(), id.clone());
            let (current, show) = (current.clone(), show.clone());
            glib::spawn_future_local(async move {
                let saved = context.backend.set_channel_notifications(&id, wanted).await;
                context.channel_changes.borrow_mut().remove(&id);
                let shown = if saved.is_ok() { wanted } else { before };
                current.set(shown);
                show(shown, false);
                if saved.is_err()
                    && let Some(near) = near
                {
                    crate::ui::form::toast(&near, &gettext("Could not change the notifications"));
                }
            });
        }
    };
    level.connect_activate({
        let (current, change) = (current.clone(), change.clone());
        move |_, key| {
            if let Some(key) = key.and_then(|key| key.get::<String>()) {
                let level = ChannelNotificationLevel::from_key(&key);
                change(with_level(current.get(), level));
            }
        }
    });
    replies.connect_activate(move |_, _| {
        let now = current.get();
        change(ChannelNotifications {
            include_replies: !now.include_replies,
            ..now
        });
    });
    let group = gio::SimpleActionGroup::new();
    group.add_action(&level);
    group.add_action(&replies);
    row.insert_action_group(GROUP, Some(&group));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_notifications_means_none_for_replies() {
        let all = ChannelNotifications {
            level: ChannelNotificationLevel::BannerAndFeed,
            include_replies: true,
        };
        let feed = with_level(all, ChannelNotificationLevel::Feed);
        assert!(feed.include_replies);
        assert!(!with_level(feed, ChannelNotificationLevel::Off).include_replies);
    }
}
