//! Your status, as in Teams' account menu: your picture with the presence dot in the sidebar
//! header, and a menu to set a status, how long it lasts, reset it, and a status message.
//! Changes go to the Teams account (`Command::SetAvailability`, `Command::SetStatusNote`), so
//! every Teams client shows them. With more than one organization the menu lists them under your
//! name, as Rusty Teams' account menu (`crates/app/src/views/status_menu.rs`): the open one
//! checked, the others with their count of chats with new messages and a warning sign when they
//! need a new sign-in; picking one switches to it.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use chatsvc::{ForcedKind, PresenceStatus, StatusNote};
use chrono::Local;
use gtk::{gio, glib};

use super::Ctx;
use crate::backend::Command;
use crate::format::Clock;
use crate::i18n::{gettext, tr, trn};
use crate::status::{
    self, CHOICES, NOTE_LIMIT, NoteDuration, Shown, StatusDuration, choice_label, presence_text,
    summary,
};

pub struct StatusMenu {
    pub button: gtk::MenuButton,
    context: Ctx,
    status: RefCell<PresenceStatus>,
    button_dot: gtk::Box,
    header_avatar: adw::Avatar,
    header_name: gtk::Label,
    header_dot: gtk::Box,
    header_state: gtk::Label,
    header_note: gtk::Label,
    set: gio::SimpleAction,
    duration: gio::SimpleAction,
    /// The section holding the Duration entry, whose label says why it is greyed.
    more: gio::Menu,
    durations: gio::Menu,
    reset: gio::SimpleAction,
    toast: RefCell<Option<super::call::Toast>>,
    orgs: gtk::Box,
    org_list: gtk::ListBox,
    /// The org of each row, and whether it is the open one.
    org_rows: Rc<RefCell<Vec<(String, bool)>>>,
    sign_in_badge: gtk::Image,
}

/// The Duration entry of the status menu. While no status of your own (other than Available)
/// is set there is nothing to time, so the entry is greyed and its label says what to do first.
fn duration_entry(durations: &gio::Menu, can_time: bool) -> gio::MenuItem {
    if can_time {
        gio::MenuItem::new_submenu(Some(&gettext("Duration")), durations)
    } else {
        gio::MenuItem::new(
            Some(&gettext("Duration (Set a Status First)")),
            Some("status.duration-unavailable"),
        )
    }
}

/// A presence dot in Teams' colours.
pub(crate) fn dot(size: i32) -> gtk::Box {
    let dot = gtk::Box::builder()
        .width_request(size)
        .height_request(size)
        .halign(gtk::Align::End)
        .valign(gtk::Align::End)
        .css_classes(["presence-dot"])
        .build();
    dot.set_accessible_role(gtk::AccessibleRole::Presentation);
    dot
}

pub(crate) fn show(dot: &gtk::Box, shown: Shown) {
    for other in Shown::ALL {
        dot.remove_css_class(other.css_class());
    }
    dot.add_css_class(shown.css_class());
}

pub(crate) fn with_dot(avatar: &adw::Avatar, dot: &gtk::Box) -> gtk::Overlay {
    let overlay = gtk::Overlay::builder()
        .child(avatar)
        .halign(gtk::Align::Center)
        .valign(gtk::Align::Center)
        .build();
    overlay.add_overlay(dot);
    overlay
}

impl StatusMenu {
    pub fn new(context: Ctx) -> Rc<StatusMenu> {
        // A personal account sets no status here: the menu is its picture and name.
        let own_status = context.backend.capabilities().own_status;
        let name = context.backend.my_name().unwrap_or_default();
        let me = context.me();
        let button_avatar = context.avatar(me.as_deref(), &name, 24);
        let button_dot = dot(10);
        button_dot.set_visible(own_status);
        let button_picture = with_dot(&button_avatar, &button_dot);
        // Rusty Teams puts the sign of an org that needs a sign-in on the picture's corner.
        let sign_in_badge = gtk::Image::builder()
            .icon_name("dialog-warning-symbolic")
            .pixel_size(10)
            .halign(gtk::Align::Start)
            .valign(gtk::Align::Start)
            .css_classes(["org-sign-in-badge"])
            .tooltip_text(crate::orgs::sign_in_problem())
            .visible(false)
            .build();
        button_picture.add_overlay(&sign_in_badge);
        let button = gtk::MenuButton::builder()
            .child(&button_picture)
            .tooltip_text(gettext("Set Status"))
            .css_classes(["flat", "status-button"])
            .build();

        let header_avatar = context.avatar(me.as_deref(), &name, 40);
        let header_dot = dot(12);
        header_dot.set_visible(own_status);
        let header_name = gtk::Label::builder()
            .label(&name)
            .xalign(0.0)
            .css_classes(["heading"])
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build();
        let header_state = gtk::Label::builder()
            .xalign(0.0)
            .css_classes(["caption"])
            .visible(own_status)
            .build();
        let header_note = gtk::Label::builder()
            .xalign(0.0)
            .wrap(true)
            .max_width_chars(30)
            .lines(3)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .css_classes(["caption", "dimmed"])
            .visible(false)
            .build();
        let text = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .valign(gtk::Align::Center)
            .spacing(2)
            .build();
        text.append(&header_name);
        text.append(&header_state);
        text.append(&header_note);
        let header = gtk::Box::builder()
            .spacing(12)
            .margin_start(6)
            .margin_end(6)
            .margin_top(6)
            .margin_bottom(6)
            .build();
        header.append(&with_dot(&header_avatar, &header_dot));
        header.append(&text);
        let org_list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["org-list"])
            .build();
        org_list.update_property(&[gtk::accessible::Property::Label(&gettext("Organizations"))]);
        let orgs = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .visible(false)
            .build();
        orgs.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        orgs.append(&org_list);
        let card = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .build();
        card.append(&header);
        card.append(&orgs);

        let menu = gio::Menu::new();
        let top = gio::Menu::new();
        let item = gio::MenuItem::new(None, None);
        item.set_attribute_value("custom", Some(&"header".to_variant()));
        top.append_item(&item);
        menu.append_section(None, &top);
        let more = gio::Menu::new();
        let durations = gio::Menu::new();
        if own_status {
            let choices = gio::Menu::new();
            for kind in CHOICES {
                choices.append(
                    Some(&presence_text(choice_label(kind))),
                    Some(&format!("status.set::{}", kind.code())),
                );
            }
            menu.append_section(None, &choices);
            for (index, duration) in StatusDuration::ALL.iter().enumerate() {
                let item = gio::MenuItem::new(Some(&gettext(duration.label())), None);
                item.set_action_and_target_value(
                    Some("status.duration"),
                    Some(&(index as u32).to_variant()),
                );
                durations.append_item(&item);
            }
            more.append_item(&duration_entry(&durations, true));
            more.append(Some(gettext("Reset Status").as_str()), Some("status.reset"));
            menu.append_section(None, &more);
            let message = gio::Menu::new();
            message.append(
                Some(gettext("Set Status Message…").as_str()),
                Some("status.message"),
            );
            // Teams' "Schedule out of office", under the status message. A guest org's mailbox
            // is not yours: Preferences says so.
            if !context.guest_org {
                message.append(
                    Some(&gettext("Schedule Out of Office…")),
                    Some("status.out-of-office"),
                );
            }
            menu.append_section(None, &message);
        }
        // Rusty Teams' Switch account: asks for another email, work or personal.
        let account = gio::Menu::new();
        if context.backend.capabilities().own_picture {
            account.append(
                Some(&gettext("Change Picture…")),
                Some("status.change-picture"),
            );
        }
        account.append(
            Some(gettext("Switch Account…").as_str()),
            Some("app.switch-account"),
        );
        menu.append_section(None, &account);
        let popover = gtk::PopoverMenu::from_model(Some(&menu));
        popover.add_child(&card, "header");
        button.set_popover(Some(&popover));

        let set =
            gio::SimpleAction::new_stateful("set", Some(glib::VariantTy::STRING), &"".to_variant());
        let duration = gio::SimpleAction::new("duration", Some(glib::VariantTy::UINT32));
        // Always disabled: the greyed Duration entry shown instead of the submenu while there is
        // nothing to time, so it can't open with every duration greyed (Rusty disables the entry).
        let duration_menu = gio::SimpleAction::new("duration-unavailable", None);
        duration_menu.set_enabled(false);
        let reset = gio::SimpleAction::new("reset", None);
        let message_action = gio::SimpleAction::new("message", None);
        let group = gio::SimpleActionGroup::new();
        group.add_action(&set);
        group.add_action(&duration);
        group.add_action(&duration_menu);
        group.add_action(&reset);
        group.add_action(&message_action);
        let out_of_office = gio::SimpleAction::new("out-of-office", None);
        group.add_action(&out_of_office);
        let change_picture = gio::SimpleAction::new("change-picture", None);
        let (picture_of, near) = (context.clone(), button.downgrade());
        change_picture.connect_activate(move |_, _| {
            if let Some(near) = near.upgrade() {
                super::own_picture::open(&picture_of, near.upcast_ref());
            }
        });
        group.add_action(&change_picture);
        button.insert_action_group("status", Some(&group));

        let this = Rc::new(StatusMenu {
            button,
            context,
            status: RefCell::default(),
            button_dot,
            header_avatar,
            header_name,
            header_dot,
            header_state,
            header_note,
            set,
            duration,
            more,
            durations,
            reset,
            toast: RefCell::default(),
            orgs,
            org_list,
            org_rows: Rc::default(),
            sign_in_badge,
        });
        {
            let (rows, popover, button) =
                (this.org_rows.clone(), popover.clone(), this.button.clone());
            this.org_list.connect_row_activated(move |_, row| {
                let picked = usize::try_from(row.index())
                    .ok()
                    .and_then(|index| rows.borrow().get(index).cloned());
                popover.popdown();
                if let Some((id, false)) = picked {
                    let _ = button.activate_action("app.switch-org", Some(&id.to_variant()));
                }
            });
        }
        let weak = Rc::downgrade(&this);
        this.set.connect_activate(move |_, target| {
            let (Some(this), Some(code)) = (weak.upgrade(), target.and_then(|t| t.str())) else {
                return;
            };
            if let Some(kind) = ForcedKind::from_code(code) {
                this.set_availability(Some(status::forced(kind, None)));
            }
        });
        let weak = Rc::downgrade(&this);
        this.duration.connect_activate(move |_, target| {
            let Some(this) = weak.upgrade() else {
                return;
            };
            let duration = target
                .and_then(|target| target.get::<u32>())
                .and_then(|index| StatusDuration::ALL.get(index as usize).copied());
            if let (Some(kind), Some(duration)) = (this.duration_target(), duration) {
                this.set_availability(Some(status::forced(kind, Some(duration))));
            }
        });
        let weak = Rc::downgrade(&this);
        this.reset.connect_activate(move |_, _| {
            if let Some(this) = weak.upgrade() {
                this.set_availability(None);
            }
        });
        let weak = Rc::downgrade(&this);
        message_action.connect_activate(move |_, _| {
            if let Some(this) = weak.upgrade() {
                this.message_dialog();
            }
        });
        let weak = Rc::downgrade(&this);
        out_of_office.connect_activate(move |_, _| {
            let Some(this) = weak.upgrade() else {
                return;
            };
            let toast = Rc::downgrade(&this);
            super::out_of_office::show(
                &this.button,
                &this.context,
                Rc::new(move |text: &str| {
                    if let Some(this) = toast.upgrade()
                        && let Some(toast) = this.toast.borrow().as_ref()
                    {
                        toast(text);
                    }
                }),
            );
        });
        this.refresh();
        this
    }

    pub fn set_toast(&self, toast: impl Fn(&str) + 'static) {
        *self.toast.borrow_mut() = Some(Box::new(toast));
    }

    /// The organizations to switch between; nothing shows for a single one.
    pub fn set_orgs(&self, rows: &[crate::orgs::Row], any_sign_in: bool) {
        self.orgs.set_visible(!rows.is_empty());
        self.sign_in_badge.set_visible(any_sign_in);
        self.org_list.remove_all();
        for row in rows {
            self.org_list.append(&org_row(row));
        }
        *self.org_rows.borrow_mut() = rows
            .iter()
            .map(|row| (row.id.clone(), row.active))
            .collect();
    }

    /// Teams reported the status (at start, after a change, or set in another client).
    pub fn apply(&self, status: PresenceStatus) {
        *self.status.borrow_mut() = status;
        self.refresh();
    }

    /// The status as the button shows it, for the tray.
    pub fn current(&self) -> PresenceStatus {
        self.status.borrow().clone()
    }

    /// A change did not go through (`Event::StatusFailed`'s text); Teams' status comes back by
    /// itself.
    pub fn failed(&self, text: &str) {
        if let Some(toast) = self.toast.borrow().as_ref() {
            toast(&gettext(text));
        }
    }

    /// Your name and picture arrive after sign-in.
    pub fn identity_changed(&self) {
        let name = self.context.backend.my_name().unwrap_or_default();
        self.header_name.set_label(&name);
        self.header_avatar.set_text(Some(&name));
        let me = self.context.me();
        let picture = self.context.avatar(me.as_deref(), &name, 40);
        self.header_avatar
            .set_custom_image(picture.custom_image().as_ref());
        if let Some(overlay) = self.button.child().and_downcast::<gtk::Overlay>()
            && let Some(avatar) = overlay.child().and_downcast::<adw::Avatar>()
        {
            avatar.set_text(Some(&name));
            avatar.set_custom_image(picture.custom_image().as_ref());
        }
    }

    /// The status Duration applies to: the one you set, unless it is Available.
    fn duration_target(&self) -> Option<ForcedKind> {
        self.status
            .borrow()
            .forced
            .map(|forced| forced.kind)
            .filter(|kind| *kind != ForcedKind::Available)
    }

    fn set_availability(&self, forced: Option<chatsvc::ForcedAvailability>) {
        let optimistic = status::with_forced(&self.status.borrow(), forced);
        self.apply(optimistic);
        self.context.backend.send(Command::SetAvailability(forced));
    }

    fn set_note(&self, note: Option<StatusNote>) {
        let optimistic = status::with_note(&self.status.borrow(), note.clone());
        self.apply(optimistic);
        self.context.backend.send(Command::SetStatusNote(note));
    }

    pub fn refresh(&self) {
        let status = self.status.borrow().clone();
        let summary = summary(&status, &Local::now(), Clock::current());
        show(&self.button_dot, summary.shown);
        show(&self.header_dot, summary.shown);
        let state = match &summary.until {
            Some(until) => tr!("{status} · {until}", status = summary.label, until = until),
            None => summary.label.clone(),
        };
        self.header_state.set_label(&state);
        if self.context.backend.capabilities().own_status {
            self.button
                .set_tooltip_text(Some(&tr!("Your status: {state}", state = state)));
        } else {
            self.button
                .set_tooltip_text(Some(gettext("Account").as_str()));
        }
        let note = status.note.as_ref().map(|note| note.text.trim().to_owned());
        self.header_note
            .set_label(note.as_deref().unwrap_or_default());
        self.header_note
            .set_visible(note.is_some_and(|note| !note.is_empty()));
        let current = status.forced.map(|forced| forced.kind.code()).unwrap_or("");
        self.set.set_state(&current.to_variant());
        let can_time = self.duration_target().is_some();
        self.duration.set_enabled(can_time);
        let shows_submenu =
            self.more.n_items() > 0 && self.more.item_link(0, gio::MENU_LINK_SUBMENU).is_some();
        if self.more.n_items() > 0 && shows_submenu != can_time {
            self.more.remove(0);
            self.more
                .insert_item(0, &duration_entry(&self.durations, can_time));
        }
        self.reset.set_enabled(status.forced.is_some());
    }

    /// Teams' "Set Status Message" dialog, built like Schedule Out of Office.
    fn message_dialog(self: &Rc<Self>) {
        let current = self.status.borrow().note.clone();
        let dialog = adw::Dialog::builder()
            .title(gettext("Set Status Message"))
            .content_width(460)
            .build();
        let cancel = gtk::Button::builder().label(gettext("Cancel")).build();
        let save = gtk::Button::builder()
            .label(gettext("Save"))
            .css_classes(["suggested-action"])
            .build();
        let header = adw::HeaderBar::builder()
            .show_start_title_buttons(false)
            .show_end_title_buttons(false)
            .build();
        header.pack_start(&cancel);
        header.pack_end(&save);

        let (text, frame) = super::out_of_office::message_view(&gettext("Status Message"));
        let buffer = text.buffer();
        buffer.set_text(current.as_ref().map_or("", |note| note.text.as_str()));
        let count = gtk::Label::builder()
            .xalign(1.0)
            .margin_top(6)
            .css_classes(["caption", "dimmed", "numeric"])
            .build();
        let message = adw::PreferencesGroup::new();
        message.add(&frame);
        message.add(&count);

        let show_when_messaged = adw::SwitchRow::builder()
            .title(gettext("Show When People Message Me"))
            .active(current.as_ref().is_some_and(|note| note.show_when_messaged))
            .build();
        let labels = NoteDuration::ALL.map(|duration| gettext(duration.label()));
        let default = NoteDuration::ALL
            .iter()
            .position(|duration| *duration == NoteDuration::DEFAULT)
            .unwrap_or(0);
        let clear_after = adw::ComboRow::builder()
            .title(gettext("Clear Status Message After"))
            .model(&gtk::StringList::new(
                &labels.each_ref().map(String::as_str),
            ))
            .selected(default as u32)
            .build();
        let options = adw::PreferencesGroup::new();
        options.add(&show_when_messaged);
        options.add(&clear_after);

        let page = adw::PreferencesPage::new();
        page.add(&message);
        page.add(&options);
        // Not a warning colour: a cleared message is written again in a moment.
        let clear = adw::ButtonRow::builder()
            .title(gettext("Clear Message"))
            .build();
        if current.is_some() {
            let group = adw::PreferencesGroup::new();
            group.add(&clear);
            page.add(&group);
        }
        let view = adw::ToolbarView::builder().content(&page).build();
        view.add_top_bar(&header);
        dialog.set_child(Some(&view));

        let had_message = current.is_some();
        let typed = |buffer: &gtk::TextBuffer| {
            let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), false);
            status::clamp_note(text.trim())
        };
        let update = {
            // Save holds the buffer: the other way round only weakly, or neither ever goes.
            let save = save.downgrade();
            move |buffer: &gtk::TextBuffer| {
                count.set_label(&format!("{}/{NOTE_LIMIT}", buffer.char_count()));
                // Saving no text clears the message there was; without one there is nothing to do.
                if let Some(save) = save.upgrade() {
                    save.set_sensitive(had_message || !typed(buffer).is_empty());
                }
            }
        };
        update(&buffer);
        buffer.connect_changed(update);
        // Only what fits goes in. Cut off once it is in, the buffer would lose the place it is
        // still inserting at.
        buffer.connect_insert_text(|buffer, at, text| {
            let room = NOTE_LIMIT.saturating_sub(buffer.char_count() as usize);
            if text.chars().count() > room {
                buffer.stop_signal_emission_by_name("insert-text");
                let fits: String = text.chars().take(room).collect();
                if !fits.is_empty() {
                    buffer.insert(at, &fits);
                }
            }
        });
        cancel.connect_clicked({
            let dialog = dialog.downgrade();
            move |_| {
                if let Some(dialog) = dialog.upgrade() {
                    dialog.close();
                }
            }
        });
        clear.connect_activated({
            let (dialog, weak) = (dialog.downgrade(), Rc::downgrade(self));
            move |_| {
                if let Some(dialog) = dialog.upgrade() {
                    dialog.close();
                }
                if let Some(this) = weak.upgrade() {
                    this.set_note(None);
                }
            }
        });
        save.connect_clicked({
            let (dialog, weak) = (dialog.downgrade(), Rc::downgrade(self));
            move |_| {
                if let Some(dialog) = dialog.upgrade() {
                    dialog.close();
                }
                let Some(this) = weak.upgrade() else {
                    return;
                };
                let text = typed(&buffer);
                if text.is_empty() {
                    this.set_note(None);
                    return;
                }
                let duration = NoteDuration::ALL
                    .get(clear_after.selected() as usize)
                    .copied()
                    .unwrap_or(NoteDuration::DEFAULT);
                this.set_note(Some(StatusNote {
                    text,
                    show_when_messaged: show_when_messaged.is_active(),
                    expires_at: duration.expires_at(Local::now()),
                }));
            }
        });
        dialog.set_default_widget(Some(&save));
        dialog.set_focus(Some(&text));
        dialog.present(Some(&self.button));
    }
}

/// A check on the open org, the name, the warning or blocked sign right after it and the unread
/// count.
fn org_row(row: &crate::orgs::Row) -> gtk::ListBoxRow {
    let line = gtk::Box::builder()
        .spacing(6)
        .margin_start(6)
        .margin_end(6)
        .margin_top(6)
        .margin_bottom(6)
        .build();
    let check = gtk::Image::from_icon_name("object-select-symbolic");
    check.set_opacity(if row.active { 1.0 } else { 0.0 });
    check.set_accessible_role(gtk::AccessibleRole::Presentation);
    line.append(&check);
    line.append(
        &gtk::Label::builder()
            .label(&row.label)
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build(),
    );
    let mut description = Vec::new();
    if row.active {
        description.push(gettext("Current organization"));
    }
    if row.sign_in {
        let sign = gtk::Image::builder()
            .icon_name("dialog-warning-symbolic")
            .css_classes(["warning"])
            .tooltip_text(crate::orgs::sign_in_problem())
            .build();
        line.append(&sign);
        description.push(crate::orgs::sign_in_problem());
    }
    // Muted: nothing to fix, unlike the sign-in warning (Rusty Teams' `live_blocked_sign`).
    if row.live_blocked {
        let sign = gtk::Image::builder()
            .icon_name("notifications-disabled-symbolic")
            .css_classes(["dimmed"])
            .tooltip_text(crate::orgs::live_blocked())
            .build();
        line.append(&sign);
        description.push(crate::orgs::live_blocked());
    }
    line.append(&gtk::Box::builder().hexpand(true).build());
    if row.unread > 0 {
        line.append(
            &gtk::Label::builder()
                .label(row.unread.to_string())
                .valign(gtk::Align::Center)
                .css_classes(["org-unread", "caption-heading"])
                .build(),
        );
        description.push(trn!(
            "{count} unread",
            "{count} unread",
            row.unread,
            count = row.unread,
        ));
    }
    let item = gtk::ListBoxRow::builder().child(&line).build();
    item.update_property(&[gtk::accessible::Property::Label(&row.label)]);
    if !description.is_empty() {
        item.update_property(&[gtk::accessible::Property::Description(
            &description.join(", "),
        )]);
    }
    item
}
