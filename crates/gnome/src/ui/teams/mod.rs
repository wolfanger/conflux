//! Teams and channels as their owners and members manage them, after Rusty Teams' sidebar menus
//! and `team_dialogs.rs`: the menus of the rows, and what they open.

mod dialogs;
mod manage;

use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};
use store::{ChannelLock, ChannelRecord, SidebarTeam, TeamRights};

use super::Ctx;
use crate::backend::Command;
use crate::backend::teams::{TeamAnswer, TeamRequest};
use crate::i18n::gettext;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelKind {
    General,
    Standard,
    Private,
    Shared,
}

impl ChannelKind {
    fn of(name: &str, general: bool, membership_type: Option<&str>) -> Self {
        match membership_type.map(str::to_ascii_lowercase).as_deref() {
            Some("private") => ChannelKind::Private,
            Some("shared") => ChannelKind::Shared,
            _ if general || name == "General" => ChannelKind::General,
            _ => ChannelKind::Standard,
        }
    }
}

/// What you can do with a channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ChannelRights {
    pub edit: bool,
    /// Its replies in a pane or under the posts: only standard channels can change it.
    pub layout: bool,
    pub delete: bool,
    pub leave: bool,
}

/// As Rusty Teams: private channels are managed by the owners of the team, the channel's own
/// owner role is not known.
fn channel_rights(
    rights: TeamRights,
    kind: ChannelKind,
    can_leave: bool,
    archived: bool,
) -> ChannelRights {
    let (edit, delete) = match kind {
        ChannelKind::General | ChannelKind::Shared => (false, false),
        ChannelKind::Private => (rights.owner, rights.owner),
        ChannelKind::Standard => (rights.edit_channel, rights.delete_channel),
    };
    ChannelRights {
        edit: edit && !archived,
        layout: edit && !archived && kind == ChannelKind::Standard,
        delete: delete && !archived,
        leave: can_leave,
    }
}

/// What the menu of a team offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TeamMenu {
    pub manage: bool,
    pub add_channel: bool,
    pub leave: bool,
    pub edit: bool,
    pub archive: bool,
    pub restore: bool,
    pub delete: bool,
}

/// Whether you own the team. Of an archived one Teams' rights say only that its owner can leave.
fn owns(rights: TeamRights, archived: bool) -> bool {
    rights.owner || (archived && rights.leave)
}

fn team_menu(rights: TeamRights, archived: bool) -> TeamMenu {
    let owner = owns(rights, archived);
    TeamMenu {
        manage: true,
        add_channel: rights.add_channel && !archived,
        leave: rights.leave,
        edit: rights.owner && !archived,
        archive: rights.owner && !archived,
        restore: owner && archived,
        delete: owner,
    }
}

fn is_archived(team: &SidebarTeam) -> bool {
    team.channels.iter().any(|channel| {
        team.channel_access(&channel.id).post_lock == Some(ChannelLock::TeamArchived)
    })
}

/// What the menu of this team offers.
pub fn menu_of(team: &SidebarTeam) -> TeamMenu {
    team_menu(team.rights, is_archived(team))
}

/// What the menu of this channel offers. `general`: the id of the team's General channel.
pub fn rights_in(
    team: &SidebarTeam,
    channel: &ChannelRecord,
    general: Option<&str>,
) -> ChannelRights {
    let kind = kind_of(channel, general);
    channel_rights(
        team.rights,
        kind,
        team.channel_access(&channel.id).can_leave,
        is_archived(team),
    )
}

fn kind_of(channel: &ChannelRecord, general: Option<&str>) -> ChannelKind {
    ChannelKind::of(
        &channel.name,
        general == Some(channel.id.as_str()),
        channel.membership_type.as_deref(),
    )
}

/// A channel as its dialogs need it.
#[derive(Debug, Clone)]
pub struct Channel {
    pub id: String,
    pub name: String,
    pub kind: ChannelKind,
    pub threaded: bool,
    pub rights: ChannelRights,
}

#[derive(Clone)]
pub struct Teams {
    context: Ctx,
}

impl Teams {
    /// The actions of the menus in the list of teams.
    pub fn install(context: Ctx, list: &gtk::ListBox) -> Teams {
        let teams = Teams { context };
        let group = gio::SimpleActionGroup::new();
        type Run = fn(&Teams, &gtk::Widget, &str);
        let actions: [(&str, Run); 11] = [
            ("manage", |this, near, id| {
                this.with_team(id, |team| manage::show(&this.context, near, team));
            }),
            ("add-channel", |this, near, id| {
                this.with_team(id, |team| {
                    dialogs::create_channel(&this.context, near, team)
                });
            }),
            ("edit", |this, near, id| {
                this.with_team(id, |team| dialogs::edit_team(&this.context, near, team));
            }),
            ("picture", |this, near, id| {
                dialogs::change_picture(&this.context, near, id);
            }),
            ("archive", |this, near, id| {
                this.with_team(id, |team| dialogs::archive_team(&this.context, near, team));
            }),
            ("restore", |this, near, id| {
                dialogs::restore_team(&this.context, near, id);
            }),
            ("delete", |this, near, id| {
                this.with_team(id, |team| dialogs::delete_team(&this.context, near, team));
            }),
            ("leave", |this, near, id| {
                this.with_team(id, |team| dialogs::leave_team(&this.context, near, team));
            }),
            ("channel-edit", |this, near, id| {
                this.with_channel(id, |channel| {
                    dialogs::edit_channel(&this.context, near, channel);
                });
            }),
            ("channel-delete", |this, near, id| {
                this.with_channel(id, |channel| {
                    dialogs::delete_channel(&this.context, near, channel);
                });
            }),
            ("channel-leave", |this, near, id| {
                this.with_channel(id, |channel| {
                    dialogs::leave_channel(&this.context, near, channel);
                });
            }),
        ];
        for (name, run) in actions {
            let action = gio::SimpleAction::new(name, Some(glib::VariantTy::STRING));
            let (this, near) = (teams.clone(), list.downgrade());
            action.connect_activate(move |_, id| {
                if let (Some(near), Some(id)) =
                    (near.upgrade(), id.and_then(|id| id.get::<String>()))
                {
                    run(&this, near.upcast_ref(), &id);
                }
            });
            group.add_action(&action);
        }
        list.insert_action_group("team", Some(&group));
        teams
    }

    pub fn create_team(&self, near: &gtk::Widget) {
        dialogs::create_team(&self.context, near);
    }

    pub fn join_team(&self, near: &gtk::Widget) {
        dialogs::join_team(&self.context, near);
    }

    /// The team as it is now, not as it was when its row was drawn.
    fn with_team(&self, id: &str, run: impl FnOnce(&SidebarTeam)) {
        let sidebar = self.context.backend.store.sidebar().unwrap_or_default();
        if let Some(team) = sidebar.teams.iter().find(|team| team.team.id == id) {
            run(team);
        }
    }

    fn with_channel(&self, id: &str, run: impl FnOnce(&Channel)) {
        if let Some(channel) = self.channel(id) {
            run(&channel);
        }
    }

    fn channel(&self, id: &str) -> Option<Channel> {
        let store = &self.context.backend.store;
        let sidebar = store.sidebar().unwrap_or_default();
        let (team, channel) = sidebar.teams.iter().find_map(|team| {
            let channel = team.channels.iter().find(|channel| channel.id == id)?;
            Some((team, channel))
        })?;
        let general = store.team_thread_id(&team.team.id).ok().flatten();
        Some(Channel {
            id: id.to_owned(),
            name: channel.name.clone(),
            kind: kind_of(channel, general.as_deref()),
            threaded: store.channel_threaded(id).unwrap_or(false),
            rights: rights_in(team, channel, general.as_deref()),
        })
    }

    pub fn team_model(offered: TeamMenu, id: &str) -> gio::Menu {
        let section = |entries: &[(bool, String, &str)]| {
            let section = gio::Menu::new();
            for (_, label, action) in entries.iter().filter(|entry| entry.0) {
                section.append_item(&entry(label, action, id));
            }
            section
        };
        let menu = gio::Menu::new();
        let sections = [
            section(&[
                (offered.manage, gettext("Manage Team"), "team.manage"),
                (
                    offered.add_channel,
                    gettext("Add Channel…"),
                    "team.add-channel",
                ),
            ]),
            section(&[
                (offered.edit, gettext("Edit Team…"), "team.edit"),
                (offered.edit, gettext("Change Picture…"), "team.picture"),
                (offered.archive, gettext("Archive Team…"), "team.archive"),
                (offered.restore, gettext("Restore Team"), "team.restore"),
            ]),
            section(&[
                (offered.leave, gettext("Leave Team…"), "team.leave"),
                (offered.delete, gettext("Delete Team…"), "team.delete"),
            ]),
        ];
        for section in sections {
            if section.n_items() > 0 {
                menu.append_section(None, &section);
            }
        }
        menu
    }

    pub fn channel_model(rights: ChannelRights, id: &str) -> gio::Menu {
        let menu = gio::Menu::new();
        for (offered, label, action) in [
            (rights.edit, gettext("Edit Channel…"), "team.channel-edit"),
            (
                rights.leave,
                gettext("Leave Channel…"),
                "team.channel-leave",
            ),
            (
                rights.delete,
                gettext("Delete Channel…"),
                "team.channel-delete",
            ),
        ] {
            if offered {
                menu.append_item(&entry(&label, action, id));
            }
        }
        menu
    }

    /// The menu at the end of a row, also by a right click on it. A channel you can do nothing
    /// with has none.
    pub fn add_menu(row: &gtk::ListBoxRow, content: &gtk::Box, model: &gio::Menu, channel: bool) {
        if model.n_items() == 0 {
            return;
        }
        let button = gtk::MenuButton::builder()
            .icon_name("view-more-symbolic")
            .menu_model(model)
            .tooltip_text(if channel {
                gettext("Channel Options")
            } else {
                gettext("Team Options")
            })
            .valign(gtk::Align::Center)
            .css_classes(["flat", "row-menu"])
            .build();
        content.append(&button);
        let click = gtk::GestureClick::builder().button(3).build();
        let opened = button.downgrade();
        click.connect_pressed(move |gesture, _, _, _| {
            if let Some(button) = opened.upgrade() {
                gesture.set_state(gtk::EventSequenceState::Claimed);
                button.popup();
            }
        });
        row.add_controller(click);
    }
}

fn entry(label: &str, action: &str, id: &str) -> gio::MenuItem {
    let entry = gio::MenuItem::new(Some(label), None);
    entry.set_action_and_target_value(Some(action), Some(&id.to_variant()));
    entry
}

/// Asks Teams, or the demo.
async fn ask(context: &Ctx, request: TeamRequest) -> Result<TeamAnswer, String> {
    let (reply, answer) = async_channel::bounded(1);
    context.backend.send(Command::Team { request, reply });
    match answer.recv().await {
        Ok(answer) => answer,
        Err(error) => Err(error.to_string()),
    }
}

/// Asks, and goes on with the answer where the windows are.
fn ask_then(
    context: &Ctx,
    request: TeamRequest,
    then: impl FnOnce(Result<TeamAnswer, String>) + 'static,
) {
    let context = context.clone();
    glib::spawn_future_local(async move { then(ask(&context, request).await) });
}

/// A short notice over the window of this widget.
fn toast(near: &gtk::Widget, text: &str) {
    let overlay = near
        .ancestor(adw::ToastOverlay::static_type())
        .and_downcast::<adw::ToastOverlay>();
    match overlay {
        Some(overlay) => overlay.add_toast(
            adw::Toast::builder()
                .title(glib::markup_escape_text(text))
                .build(),
        ),
        None => log::warn!("no place for the notice: {text}"),
    }
}

/// Something failed for a reason only the log needs.
fn failed(what: &str, answer: &Result<TeamAnswer, String>) {
    log::warn!("{what}: {answer:?}");
}

type Then = Rc<dyn Fn()>;

#[cfg(test)]
mod tests {
    use super::*;

    fn owner() -> TeamRights {
        TeamRights {
            owner: true,
            add_channel: true,
            add_private_channel: true,
            edit_channel: true,
            delete_channel: true,
            leave: true,
            add_workflow: false,
        }
    }

    #[test]
    fn general_and_shared_channels_are_not_edited() {
        for kind in [ChannelKind::General, ChannelKind::Shared] {
            assert_eq!(
                channel_rights(owner(), kind, false, false),
                ChannelRights::default()
            );
        }
        assert_eq!(
            ChannelKind::of("Allgemein", true, Some("standard")),
            ChannelKind::General
        );
        assert_eq!(
            ChannelKind::of("Plans", false, Some("Private")),
            ChannelKind::Private
        );
    }

    #[test]
    fn a_private_channel_is_managed_by_the_team_owners() {
        let member = TeamRights {
            owner: false,
            ..owner()
        };
        let rights = channel_rights(member, ChannelKind::Private, true, false);
        assert!(!rights.edit && !rights.delete && rights.leave);
        let rights = channel_rights(owner(), ChannelKind::Private, false, false);
        assert!(rights.edit && rights.delete && !rights.layout);
        assert!(channel_rights(member, ChannelKind::Standard, false, false).layout);
    }

    #[test]
    fn an_archived_team_is_restored_before_it_changes() {
        // As Teams' rights say it of an archived team: for its owner, and for a member.
        let archived_owner = TeamRights {
            leave: true,
            ..TeamRights::default()
        };
        let menu = team_menu(archived_owner, true);
        assert!(menu.restore && menu.delete && menu.leave);
        assert!(!menu.edit && !menu.archive && !menu.add_channel);
        let menu = team_menu(TeamRights::default(), true);
        assert!(menu.manage && !menu.restore && !menu.delete && !menu.leave);
        let member = TeamRights {
            owner: false,
            ..owner()
        };
        let menu = team_menu(member, false);
        assert!(menu.leave && menu.add_channel && !menu.edit && !menu.delete);
    }
}
