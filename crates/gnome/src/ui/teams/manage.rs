//! Manage Team: its people and who asks to join, its channels with the deleted ones, what
//! members may do, the join code and the tags. After Rusty Teams' Manage Team page.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;
use store::{SidebarTeam, TeamRights};
use teams_core::{
    DeletedChannel, GiphyRating, JoinCandidate, JoinCodeRequest, JoinRefusal, TagChange,
    TagOutcome, TeamMemberChange, TeamPermission, TeamSettingChange, TeamSettings, TeamTag,
};

use super::{Then, ask_then, failed};
use crate::backend::teams::{TeamAnswer, TeamPerson, TeamRequest};
use crate::i18n::{gettext, tr, trn};
use crate::ui::Ctx;
use crate::ui::new_chat::{RESULT_LIMIT, known_people, results};

struct Manage {
    context: Ctx,
    team_id: String,
    rights: TeamRights,
    dialog: adw::PreferencesDialog,
    members: RefCell<Vec<TeamPerson>>,
    member_list: gtk::ListBox,
    member_query: RefCell<String>,
    add_member: gtk::Button,
    requests: adw::PreferencesGroup,
    request_list: gtk::ListBox,
    channel_list: gtk::ListBox,
    deleted: adw::PreferencesGroup,
    deleted_list: gtk::ListBox,
    tag_list: gtk::ListBox,
    create_tag: gtk::Button,
    /// Rows change because of an answer, not of a click.
    filling: Cell<bool>,
}

fn boxed_list() -> gtk::ListBox {
    gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build()
}

/// One line in place of the rows: loading, empty or not loaded.
fn say(list: &gtk::ListBox, text: &str) {
    list.remove_all();
    let row = adw::ActionRow::builder()
        .title(glib::markup_escape_text(text))
        .css_classes(["dimmed"])
        .build();
    list.append(&row);
}

fn page(dialog: &adw::PreferencesDialog, title: &str, icon: &str) -> adw::PreferencesPage {
    let page = adw::PreferencesPage::builder()
        .title(title)
        .icon_name(icon)
        .build();
    dialog.add(&page);
    page
}

fn group(page: &adw::PreferencesPage, title: &str) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder()
        .title(glib::markup_escape_text(title))
        .build();
    page.add(&group);
    group
}

fn went_wrong() -> String {
    gettext("Something went wrong. Please try again.")
}

fn last_owner() -> String {
    gettext("A team needs at least one owner. Make someone else an owner first.")
}

/// Owners first, each group by name, those with the text in their name or address.
fn shown_members<'a>(members: &'a [TeamPerson], query: &str) -> Vec<&'a TeamPerson> {
    let needle = query.trim().to_lowercase();
    let mut shown: Vec<&TeamPerson> = members
        .iter()
        .filter(|person| {
            let mail = person.email.as_deref().unwrap_or_default().to_lowercase();
            person.name.to_lowercase().contains(&needle) || mail.contains(&needle)
        })
        .collect();
    shown.sort_by_key(|person| (!person.owner, person.name.to_lowercase()));
    shown
}

fn refusal_text(refusal: JoinRefusal, name: &str) -> String {
    match refusal {
        JoinRefusal::TeamFull => gettext(
            "This team is full. You'll need to remove some people before approving more join requests.",
        ),
        JoinRefusal::NotAllowed => gettext("Unable to add user due to IT admin settings"),
        JoinRefusal::AlreadyMember => tr!("{name} is already a member.", name = name),
        JoinRefusal::Gone => tr!("{name} no longer has a pending request.", name = name),
        JoinRefusal::Other => gettext(
            "Something went wrong while updating join requests status. Refresh to see the latest updates.",
        ),
    }
}

/// What is wrong, if the tag was not changed.
fn tag_problem(answer: &Result<TeamAnswer, String>) -> Option<String> {
    match answer {
        Ok(TeamAnswer::Tag(outcome)) => match outcome {
            TagOutcome::Done(_) => None,
            TagOutcome::NameTaken => Some(gettext("The team already has a tag with this name.")),
            TagOutcome::NotAllowed => Some(gettext("You can't change the tags of this team.")),
            TagOutcome::LimitReached => Some(gettext(
                "The limit for tags in this team or for people in a tag is reached.",
            )),
            TagOutcome::Outdated => Some(gettext(
                "Someone else changed this tag. The tags were loaded again.",
            )),
        },
        _ => Some(went_wrong()),
    }
}

pub fn show(context: &Ctx, near: &gtk::Widget, team: &SidebarTeam) {
    let dialog = adw::PreferencesDialog::builder()
        .title(glib::markup_escape_text(&team.team.name))
        .content_width(640)
        .content_height(620)
        .search_enabled(false)
        .build();
    let archived = super::is_archived(team);

    let people = page(&dialog, &gettext("Members"), "system-users-symbolic");
    let requests = group(&people, &gettext("Pending Requests"));
    requests.set_visible(false);
    let request_list = boxed_list();
    requests.add(&request_list);
    let members = group(&people, &gettext("Members and Guests"));
    let add_member = gtk::Button::builder()
        .label(gettext("Add Member"))
        .valign(gtk::Align::Center)
        .visible(false)
        .build();
    members.set_header_suffix(Some(&add_member));
    let search = gtk::SearchEntry::builder()
        .placeholder_text(gettext("Search for members"))
        .margin_bottom(12)
        .build();
    members.add(&search);
    let member_list = boxed_list();
    members.add(&member_list);

    let channels = page(&dialog, &gettext("Channels"), "view-list-symbolic");
    let active = group(&channels, &gettext("Active"));
    let channel_list = boxed_list();
    active.add(&channel_list);
    let deleted = group(&channels, &gettext("Deleted"));
    deleted.set_visible(false);
    let deleted_list = boxed_list();
    deleted.add(&deleted_list);

    let tags = page(&dialog, &gettext("Tags"), "user-bookmarks-symbolic");
    let tag_group = group(&tags, &gettext("Tags"));
    tag_group.set_description(Some(&gettext(
        "People with a tag are reached together with an @mention.",
    )));
    let create_tag = gtk::Button::builder()
        .label(gettext("Create Tag"))
        .valign(gtk::Align::Center)
        // Its people come from the members.
        .sensitive(false)
        .visible(false)
        .build();
    tag_group.set_header_suffix(Some(&create_tag));
    let tag_list = boxed_list();
    tag_group.add(&tag_list);

    let this = Rc::new(Manage {
        context: context.clone(),
        team_id: team.team.id.clone(),
        rights: team.rights,
        dialog: dialog.clone(),
        members: RefCell::default(),
        member_list,
        member_query: RefCell::default(),
        add_member,
        requests,
        request_list,
        channel_list,
        deleted,
        deleted_list,
        tag_list,
        create_tag,
        filling: Cell::new(false),
    });
    let weak = Rc::downgrade(&this);
    search.connect_search_changed(move |search| {
        if let Some(this) = weak.upgrade() {
            this.member_query.replace(search.text().to_string());
            this.draw_members();
        }
    });
    let weak = Rc::downgrade(&this);
    this.add_member.connect_clicked(move |_| {
        if let Some(this) = weak.upgrade() {
            this.add_members();
        }
    });
    let weak = Rc::downgrade(&this);
    this.create_tag.connect_clicked(move |_| {
        if let Some(this) = weak.upgrade() {
            this.new_tag();
        }
    });
    this.draw_channels();
    this.load_members();
    this.load_tags();
    let owner = super::owns(team.rights, archived);
    if owner {
        this.load_requests();
        if !archived {
            this.settings_page();
        }
    }
    if owner || team.rights.delete_channel {
        this.load_deleted();
    }
    // The dialog keeps what its rows work with, for as long as it is open.
    let kept = RefCell::new(Some(this));
    dialog.connect_closed(move |_| {
        kept.take();
    });
    dialog.present(Some(near));
}

impl Manage {
    fn toast(&self, text: &str) {
        self.dialog.add_toast(
            adw::Toast::builder()
                .title(glib::markup_escape_text(text))
                .build(),
        );
    }

    /// Asks Teams; the answer is dropped when the dialog closed meanwhile.
    fn ask(
        self: &Rc<Self>,
        request: TeamRequest,
        then: impl FnOnce(&Rc<Self>, Result<TeamAnswer, String>) + 'static,
    ) {
        let weak = Rc::downgrade(self);
        ask_then(&self.context, request, move |answer| {
            if answer.is_err() {
                failed("manage team", &answer);
            }
            if let Some(this) = weak.upgrade() {
                then(&this, answer);
            }
        });
    }

    fn i_own_it(&self) -> bool {
        let me = self.context.me();
        self.members
            .borrow()
            .iter()
            .any(|person| person.owner && Some(&person.user_id) == me.as_ref())
    }

    fn load_members(self: &Rc<Self>) {
        if self.members.borrow().is_empty() {
            say(&self.member_list, &gettext("Loading…"));
        }
        let request = TeamRequest::Members {
            team_id: self.team_id.clone(),
        };
        self.ask(request, |this, answer| match answer {
            Ok(TeamAnswer::Members(members)) if !members.is_empty() => {
                this.members.replace(members);
                this.add_member.set_visible(this.i_own_it());
                this.create_tag.set_sensitive(true);
                this.draw_members();
            }
            _ => say(
                &this.member_list,
                &gettext("Couldn't load the members. Try again later."),
            ),
        });
    }

    fn draw_members(self: &Rc<Self>) {
        let members = self.members.borrow().clone();
        if members.is_empty() {
            return;
        }
        let shown = shown_members(&members, &self.member_query.borrow());
        if shown.is_empty() {
            say(&self.member_list, &gettext("We didn't find any matches."));
            return;
        }
        let (mine, me) = (self.i_own_it(), self.context.me());
        self.member_list.remove_all();
        for person in shown {
            let row = adw::ActionRow::builder()
                .title(glib::markup_escape_text(&person.name))
                .subtitle(glib::markup_escape_text(
                    person.email.as_deref().unwrap_or_default(),
                ))
                .build();
            let avatar = self.context.avatar(Some(&person.user_id), &person.name, 32);
            row.add_prefix(&avatar);
            let own = Some(&person.user_id) == me.as_ref();
            if person.guest || !mine {
                let role = if person.guest {
                    gettext("Guest")
                } else if person.owner {
                    gettext("Owner")
                } else {
                    gettext("Member")
                };
                let role = gtk::Label::builder()
                    .label(role)
                    .css_classes(["dimmed"])
                    .build();
                row.add_suffix(&role);
            } else {
                row.add_suffix(&self.role_choice(person));
            }
            // You leave a team, you do not remove yourself.
            if mine && !own {
                row.add_suffix(&self.remove_member(person));
            }
            self.member_list.append(&row);
        }
    }

    fn role_choice(self: &Rc<Self>, person: &TeamPerson) -> gtk::DropDown {
        let role = gtk::DropDown::from_strings(&[&gettext("Owner"), &gettext("Member")]);
        role.set_valign(gtk::Align::Center);
        role.set_selected(u32::from(!person.owner));
        role.update_property(&[gtk::accessible::Property::Label(&tr!(
            "Role of {name}",
            name = person.name
        ))]);
        let (weak, user_id) = (Rc::downgrade(self), person.user_id.clone());
        role.connect_selected_notify(move |role| {
            let Some(this) = weak.upgrade() else {
                return;
            };
            let change = if role.selected() == 0 {
                TeamMemberChange::MakeOwner
            } else {
                TeamMemberChange::MakeMember
            };
            this.change_member(&user_id, change);
        });
        role
    }

    fn remove_member(self: &Rc<Self>, person: &TeamPerson) -> gtk::Button {
        let label = tr!("Remove {name}", name = person.name);
        let remove = gtk::Button::builder()
            .icon_name("list-remove-symbolic")
            .tooltip_text(&label)
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .build();
        let (weak, person) = (Rc::downgrade(self), person.clone());
        remove.connect_clicked(move |_| {
            let Some(this) = weak.upgrade() else {
                return;
            };
            let (weak, user_id) = (Rc::downgrade(&this), person.user_id.clone());
            this.confirm(
                &tr!("Remove {name} from the team?", name = person.name),
                "",
                &gettext("Remove"),
                true,
                Rc::new(move || {
                    if let Some(this) = weak.upgrade() {
                        this.change_member(&user_id, TeamMemberChange::Remove);
                    }
                }),
            );
        });
        remove
    }

    fn change_member(self: &Rc<Self>, user_id: &str, change: TeamMemberChange) {
        let request = TeamRequest::ChangeMember {
            team_id: self.team_id.clone(),
            user_id: user_id.to_owned(),
            change,
        };
        let user_id = user_id.to_owned();
        self.ask(request, move |this, answer| {
            match answer {
                // Graph tells of a change a while later: the list changes here.
                Ok(TeamAnswer::Done) => {
                    let mut members = this.members.borrow_mut();
                    match change {
                        TeamMemberChange::Remove => {
                            members.retain(|person| person.user_id != user_id);
                        }
                        role => {
                            for person in members.iter_mut().filter(|one| one.user_id == user_id) {
                                person.owner = role == TeamMemberChange::MakeOwner;
                            }
                        }
                    }
                }
                Ok(TeamAnswer::LastOwner) => this.toast(&last_owner()),
                _ => this.toast(&went_wrong()),
            }
            this.add_member.set_visible(this.i_own_it());
            this.draw_members();
        });
    }

    fn confirm(&self, title: &str, text: &str, action: &str, destroys: bool, then: Then) {
        let alert = adw::AlertDialog::new(Some(title), Some(text));
        alert.add_responses(&[("cancel", &gettext("Cancel")), ("go", action)]);
        alert.set_response_appearance(
            "go",
            if destroys {
                adw::ResponseAppearance::Destructive
            } else {
                adw::ResponseAppearance::Suggested
            },
        );
        alert.set_default_response(Some("cancel"));
        alert.set_close_response("cancel");
        alert.connect_response(Some("go"), move |_, _| then());
        alert.present(Some(&self.dialog));
    }

    /// People to add, found by name in your chats and the directory.
    fn add_members(self: &Rc<Self>) {
        let search = gtk::SearchEntry::builder()
            .placeholder_text(gettext("Search for people"))
            .build();
        let list = boxed_list();
        list.set_visible(false);
        let content = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(12)
            .margin_start(12)
            .margin_end(12)
            .margin_top(6)
            .margin_bottom(12)
            .build();
        content.append(&search);
        content.append(&list);
        let view = adw::ToolbarView::new();
        view.add_top_bar(&adw::HeaderBar::new());
        view.set_content(Some(
            &gtk::ScrolledWindow::builder()
                .hscrollbar_policy(gtk::PolicyType::Never)
                .child(&content)
                .build(),
        ));
        let dialog = adw::Dialog::builder()
            .title(gettext("Add Member"))
            .child(&view)
            .content_width(440)
            .content_height(440)
            .build();
        let turn = Rc::new(Cell::new(0_u32));
        let weak = Rc::downgrade(self);
        let shown = list.downgrade();
        search.connect_search_changed(move |search| {
            let Some(this) = weak.upgrade() else {
                return;
            };
            turn.set(turn.get() + 1);
            let (mine, turn) = (turn.get(), turn.clone());
            let query = search.text().trim().to_owned();
            let shown = shown.clone();
            glib::spawn_future_local(async move {
                let remote = if query.is_empty() {
                    Vec::new()
                } else {
                    this.context.backend.search_people(&query).await
                };
                let Some(list) = shown.upgrade().filter(|_| turn.get() == mine) else {
                    return;
                };
                let found = if query.is_empty() {
                    Vec::new()
                } else {
                    let known = known_people(&this.context);
                    results(&known, remote, &query, &[], RESULT_LIMIT)
                };
                list.remove_all();
                list.set_visible(!query.is_empty());
                if found.is_empty() {
                    say(&list, &gettext("We didn't find any matches."));
                }
                for pick in found {
                    list.append(&this.addable_row(pick.person));
                }
            });
        });
        dialog.present(Some(&self.dialog));
        search.grab_focus();
    }

    fn addable_row(self: &Rc<Self>, person: crate::backend::Found) -> adw::ActionRow {
        let row = adw::ActionRow::builder()
            .title(glib::markup_escape_text(&person.name))
            .subtitle(glib::markup_escape_text(
                person.mail.as_deref().unwrap_or_default(),
            ))
            .build();
        row.add_prefix(&self.context.avatar(Some(&person.user_id), &person.name, 32));
        let already = self
            .members
            .borrow()
            .iter()
            .any(|member| member.user_id == person.user_id);
        let add = gtk::Button::builder()
            .label(if already {
                gettext("Added")
            } else {
                gettext("Add")
            })
            .sensitive(!already)
            .valign(gtk::Align::Center)
            .build();
        row.add_suffix(&add);
        let weak = Rc::downgrade(self);
        add.connect_clicked(move |add| {
            let Some(this) = weak.upgrade() else {
                return;
            };
            add.set_sensitive(false);
            let request = TeamRequest::AddMembers {
                team_id: this.team_id.clone(),
                user_ids: vec![person.user_id.clone()],
            };
            let (add, person) = (add.clone(), person.clone());
            this.ask(request, move |this, answer| match answer {
                Ok(TeamAnswer::NotAdded(0)) => {
                    add.set_label(&gettext("Added"));
                    this.members.borrow_mut().push(TeamPerson {
                        user_id: person.user_id,
                        name: person.name,
                        email: person.mail,
                        owner: false,
                        guest: false,
                    });
                    this.draw_members();
                }
                _ => {
                    add.set_label(&gettext("Not added"));
                    add.set_sensitive(true);
                }
            });
        });
        row
    }

    fn load_requests(self: &Rc<Self>) {
        let request = TeamRequest::JoinRequests {
            team_id: self.team_id.clone(),
        };
        self.ask(request, |this, answer| {
            this.requests.set_visible(true);
            match answer {
                Ok(TeamAnswer::JoinRequests(asked)) => {
                    this.requests.set_visible(!asked.is_empty());
                    this.request_list.remove_all();
                    for candidate in asked {
                        this.request_list.append(&this.request_row(candidate));
                    }
                }
                _ => say(
                    &this.request_list,
                    &gettext("Something went wrong and we couldn't load join requests."),
                ),
            }
        });
    }

    fn request_row(self: &Rc<Self>, candidate: JoinCandidate) -> adw::ActionRow {
        let about = [candidate.job_title.clone(), candidate.location.clone()];
        let about: Vec<String> = about.into_iter().flatten().collect();
        let row = adw::ActionRow::builder()
            .title(glib::markup_escape_text(&candidate.name))
            .subtitle(glib::markup_escape_text(&about.join(" \u{2022} ")))
            .build();
        row.add_prefix(
            &self
                .context
                .avatar(Some(&candidate.user_id), &candidate.name, 32),
        );
        let deny = gtk::Button::with_label(&gettext("Deny"));
        let accept = gtk::Button::builder()
            .label(gettext("Accept"))
            .css_classes(["suggested-action"])
            .build();
        for (button, accept) in [(&deny, false), (&accept, true)] {
            button.set_valign(gtk::Align::Center);
            row.add_suffix(button);
            let (weak, of) = (Rc::downgrade(self), row.downgrade());
            let candidate = candidate.clone();
            button.connect_clicked(move |_| {
                let (Some(this), Some(row)) = (weak.upgrade(), of.upgrade()) else {
                    return;
                };
                row.set_sensitive(false);
                let request = TeamRequest::AnswerJoinRequest {
                    team_id: this.team_id.clone(),
                    user_mri: candidate.user_mri.clone(),
                    accept,
                };
                let name = candidate.name.clone();
                this.ask(request, move |this, answer| {
                    let text = match answer {
                        Ok(TeamAnswer::Done) if accept => gettext("You accepted the request."),
                        Ok(TeamAnswer::Done) => gettext("You denied the request."),
                        Ok(TeamAnswer::Refused(refusal)) => refusal_text(refusal, &name),
                        _ => refusal_text(JoinRefusal::Other, &name),
                    };
                    this.toast(&text);
                    this.load_requests();
                    if accept {
                        this.load_members();
                    }
                });
            });
        }
        row
    }

    fn draw_channels(&self) {
        let sidebar = self.context.backend.store.sidebar().unwrap_or_default();
        let team = sidebar
            .teams
            .into_iter()
            .find(|team| team.team.id == self.team_id);
        self.channel_list.remove_all();
        for channel in team.map(|team| team.channels).unwrap_or_default() {
            let kind = match channel.membership_type.as_deref() {
                Some("private") => gettext("Private"),
                Some("shared") => gettext("Shared"),
                _ => gettext("Standard"),
            };
            let row = adw::ActionRow::builder()
                .title(glib::markup_escape_text(&channel.name))
                .subtitle(kind)
                .build();
            self.channel_list.append(&row);
        }
    }

    fn load_deleted(self: &Rc<Self>) {
        let request = TeamRequest::DeletedChannels {
            team_id: self.team_id.clone(),
        };
        self.ask(request, |this, answer| {
            let Ok(TeamAnswer::DeletedChannels(deleted)) = answer else {
                this.deleted.set_visible(true);
                say(
                    &this.deleted_list,
                    &gettext("Couldn't load the deleted channels. Try again later."),
                );
                return;
            };
            this.deleted.set_visible(!deleted.is_empty());
            this.deleted_list.remove_all();
            for channel in deleted {
                this.deleted_list.append(&this.deleted_row(channel));
            }
        });
    }

    fn deleted_row(self: &Rc<Self>, channel: DeletedChannel) -> adw::ActionRow {
        let when = channel
            .deleted_at
            .map(|at| crate::format::day_with_year(crate::format::local_day(at)));
        let row = adw::ActionRow::builder()
            .title(glib::markup_escape_text(&channel.name))
            .subtitle(glib::markup_escape_text(&when.unwrap_or_default()))
            .build();
        let restore = gtk::Button::builder()
            .label(gettext("Restore"))
            .valign(gtk::Align::Center)
            .build();
        row.add_suffix(&restore);
        let weak = Rc::downgrade(self);
        restore.connect_clicked(move |restore| {
            let Some(this) = weak.upgrade() else {
                return;
            };
            let (weak, restore, channel) = (Rc::downgrade(&this), restore.clone(), channel.clone());
            this.confirm(
                &tr!(
                    "Want to restore the \"{name}\" channel?",
                    name = channel.name
                ),
                &gettext(
                    "This will restore the channel along with all the conversations and content.",
                ),
                &gettext("Restore"),
                false,
                Rc::new(move || {
                    let Some(this) = weak.upgrade() else {
                        return;
                    };
                    restore.set_sensitive(false);
                    let request = TeamRequest::RestoreChannel {
                        team_id: this.team_id.clone(),
                        channel: channel.clone(),
                    };
                    let name = channel.name.clone();
                    this.ask(request, move |this, answer| {
                        this.toast(&match answer {
                            Ok(_) => gettext("Successfully restored channel"),
                            Err(_) => tr!(
                                "We couldn't restore the {name} channel. Try restoring it again.",
                                name = name
                            ),
                        });
                        this.draw_channels();
                        this.load_deleted();
                    });
                }),
            );
        });
        row
    }

    fn settings_page(self: &Rc<Self>) {
        let page = page(
            &self.dialog,
            &gettext("Settings"),
            "preferences-system-symbolic",
        );
        self.code_group(&page);
        let loading = group(&page, "");
        let list = boxed_list();
        say(&list, &gettext("Loading…"));
        loading.add(&list);
        let request = TeamRequest::Settings {
            team_id: self.team_id.clone(),
        };
        let page = page.downgrade();
        self.ask(request, move |this, answer| {
            let Some(page) = page.upgrade() else {
                return;
            };
            match answer {
                Ok(TeamAnswer::Settings(settings)) => {
                    page.remove(&loading);
                    this.setting_groups(&page, &settings);
                }
                _ => say(&list, &went_wrong()),
            }
        });
    }

    fn setting_groups(self: &Rc<Self>, page: &adw::PreferencesPage, settings: &TeamSettings) {
        use TeamPermission as May;
        let members = |permission| (permission, false);
        let guests = |permission| (permission, true);
        // The switches in the order of Teams' own page; an entry under another needs it.
        let groups = [
            (
                gettext("Member Permissions"),
                vec![
                    (
                        members(May::CreateChannels),
                        gettext("Create and update channels"),
                    ),
                    (
                        members(May::CreatePrivateChannels),
                        gettext("Create and update private channels"),
                    ),
                    (
                        members(May::DeleteChannels),
                        gettext("Delete and restore channels"),
                    ),
                    (members(May::AddApps), gettext("Add and remove apps")),
                    (members(May::UploadApps), gettext("Upload custom apps")),
                    (
                        members(May::ChangeTabs),
                        gettext("Create, update, and remove tabs"),
                    ),
                    (
                        members(May::ChangeConnectors),
                        gettext("Create, update, and remove connectors"),
                    ),
                    (
                        members(May::DeleteMessages),
                        gettext("Delete their messages"),
                    ),
                    (members(May::EditMessages), gettext("Edit their messages")),
                    (
                        members(May::OwnersDeleteMessages),
                        gettext("Owners can delete all messages"),
                    ),
                ],
            ),
            (
                gettext("Guest Permissions"),
                vec![
                    (
                        guests(May::CreateChannels),
                        gettext("Allow guests to create and update channels"),
                    ),
                    (
                        guests(May::DeleteChannels),
                        gettext("Allow guests to delete channels"),
                    ),
                ],
            ),
            (
                gettext("@mentions"),
                vec![
                    (
                        members(May::MentionTeam),
                        gettext("Members can mention the team"),
                    ),
                    (
                        members(May::MentionChannels),
                        gettext("Members can mention a channel"),
                    ),
                ],
            ),
            (
                gettext("Fun Stuff"),
                vec![
                    (members(May::Giphy), gettext("Enable Giphy for this team")),
                    (members(May::Stickers), gettext("Enable stickers and memes")),
                    (members(May::Memes), gettext("Allow memes to be uploaded")),
                ],
            ),
        ];
        let mut switches = Vec::new();
        for (title, entries) in groups {
            let group = group(page, &title);
            for ((permission, guest), title) in entries {
                let granted = if guest {
                    &settings.guests
                } else {
                    &settings.members
                };
                let row = adw::SwitchRow::builder()
                    .title(title)
                    .active(granted.contains(&permission))
                    .build();
                group.add(&row);
                switches.push((permission, guest, row.clone()));
                let weak = Rc::downgrade(self);
                row.connect_active_notify(move |row| {
                    if let Some(this) = weak.upgrade().filter(|this| !this.filling.get()) {
                        let on = row.is_active();
                        let change = if guest {
                            TeamSettingChange::Guests(permission, on)
                        } else {
                            TeamSettingChange::Members(permission, on)
                        };
                        this.change_switch(row, change);
                    }
                });
            }
            if switches.last().is_some_and(|last| last.0 == May::Memes) {
                group.add(&self.giphy_rating(settings.giphy_rating));
            }
        }
        // A permission that needs another is off with it, as in Teams.
        let find = |permission, guest| {
            let row = switches
                .iter()
                .find(|one| (one.0, one.1) == (permission, guest));
            row.map(|one| one.2.clone())
        };
        for (of, needs) in [
            (
                (May::CreatePrivateChannels, false),
                (May::CreateChannels, false),
            ),
            ((May::CreateChannels, true), (May::CreateChannels, false)),
            ((May::DeleteChannels, true), (May::DeleteChannels, false)),
        ] {
            if let (Some(of), Some(needs)) = (find(of.0, of.1), find(needs.0, needs.1)) {
                needs
                    .bind_property("active", &of, "sensitive")
                    .sync_create()
                    .build();
            }
        }
    }

    fn change_switch(self: &Rc<Self>, row: &adw::SwitchRow, change: TeamSettingChange) {
        // One change at a time: two could reach Teams in the other order. The row's own
        // sensitivity belongs to the permission it needs; the keyboard can still switch it, which
        // is sent when the answer is there.
        if !row.can_target() {
            return;
        }
        let on = row.is_active();
        let request = TeamRequest::ChangeSetting {
            team_id: self.team_id.clone(),
            change,
        };
        let row = row.clone();
        row.set_can_target(false);
        self.ask(request, move |this, answer| {
            row.set_can_target(true);
            if answer.is_ok() {
                let now = row.is_active();
                if now != on {
                    let change = match change {
                        TeamSettingChange::Members(what, _) => {
                            TeamSettingChange::Members(what, now)
                        }
                        TeamSettingChange::Guests(what, _) => TeamSettingChange::Guests(what, now),
                        rating @ TeamSettingChange::GiphyRating(_) => rating,
                    };
                    this.change_switch(&row, change);
                }
            } else {
                this.filling.set(true);
                row.set_active(!on);
                this.filling.set(false);
                this.toast(&went_wrong());
            }
        });
    }

    fn giphy_rating(self: &Rc<Self>, rating: GiphyRating) -> adw::ComboRow {
        const RATINGS: [GiphyRating; 3] = [
            GiphyRating::Strict,
            GiphyRating::Moderate,
            GiphyRating::NoRestriction,
        ];
        let place = |rating| RATINGS.iter().position(|one| *one == rating);
        let at = move |rating| place(rating).and_then(|index| u32::try_from(index).ok());
        let row = adw::ComboRow::builder()
            .title(gettext("Filter for Inappropriate Content"))
            .model(&gtk::StringList::new(&["G", "PG", "PG-13"]))
            .selected(at(rating).unwrap_or(0))
            .build();
        let (weak, saved) = (Rc::downgrade(self), Rc::new(Cell::new(rating)));
        row.connect_selected_notify(move |row| {
            let Some(this) = weak.upgrade().filter(|this| !this.filling.get()) else {
                return;
            };
            let Some(chosen) = RATINGS.get(row.selected() as usize).copied() else {
                return;
            };
            let request = TeamRequest::ChangeSetting {
                team_id: this.team_id.clone(),
                change: TeamSettingChange::GiphyRating(chosen),
            };
            let (row, saved) = (row.clone(), saved.clone());
            row.set_sensitive(false);
            this.ask(request, move |this, answer| {
                row.set_sensitive(true);
                if answer.is_ok() {
                    saved.set(chosen);
                    return;
                }
                this.filling.set(true);
                row.set_selected(at(saved.get()).unwrap_or(0));
                this.filling.set(false);
                this.toast(&went_wrong());
            });
        });
        row
    }

    fn code_group(self: &Rc<Self>, page: &adw::PreferencesPage) {
        let group = group(page, &gettext("Team Code"));
        group.set_description(Some(&gettext(
            "Share this code so people can join the team directly - you won't get join requests. Guests can't join with it.",
        )));
        let row = adw::ActionRow::builder().title(gettext("Loading…")).build();
        let copy = gtk::Button::builder()
            .icon_name("edit-copy-symbolic")
            .tooltip_text(gettext("Copy"))
            .css_classes(["flat"])
            .build();
        let new = gtk::Button::new();
        let remove = gtk::Button::with_label(&gettext("Remove"));
        for button in [&copy, &new, &remove] {
            button.set_valign(gtk::Align::Center);
            button.set_visible(false);
            row.add_suffix(button);
        }
        group.add(&row);
        let code: Rc<RefCell<Option<String>>> = Rc::default();
        // Without knowing it no code is offered: a new one would replace the one people have.
        let known = Rc::new(Cell::new(false));
        let show: Rc<dyn Fn(Result<TeamAnswer, String>)> = {
            let (row, copy) = (row.downgrade(), copy.downgrade());
            let (new, remove) = (new.downgrade(), remove.downgrade());
            let (code, weak, known) = (code.clone(), Rc::downgrade(self), known.clone());
            Rc::new(move |answer| {
                let (Some(row), Some(copy), Some(new), Some(remove)) = (
                    row.upgrade(),
                    copy.upgrade(),
                    new.upgrade(),
                    remove.upgrade(),
                ) else {
                    return;
                };
                row.set_sensitive(true);
                match answer {
                    Ok(TeamAnswer::Code(now)) => {
                        code.replace(now);
                        known.set(true);
                    }
                    _ => {
                        if let Some(this) = weak.upgrade() {
                            this.toast(&went_wrong());
                        }
                    }
                }
                new.set_visible(true);
                if !known.get() {
                    row.set_title(&gettext("Couldn't load the code"));
                    new.set_label(&gettext("Try Again"));
                    return;
                }
                let code = code.borrow();
                row.set_title(&match code.as_deref() {
                    Some(code) => glib::markup_escape_text(code).to_string(),
                    None => gettext("No Code"),
                });
                copy.set_visible(code.is_some());
                remove.set_visible(code.is_some());
                new.set_label(&if code.is_some() {
                    gettext("Reset")
                } else {
                    gettext("Generate")
                });
            })
        };
        let copied = code.clone();
        copy.connect_clicked(move |copy| {
            if let Some(code) = copied.borrow().as_deref() {
                copy.clipboard().set_text(code);
            }
        });
        let ask: Rc<dyn Fn(JoinCodeRequest)> = {
            let (weak, show, row) = (Rc::downgrade(self), show.clone(), row.downgrade());
            Rc::new(move |request| {
                if let (Some(this), Some(row)) = (weak.upgrade(), row.upgrade()) {
                    row.set_sensitive(false);
                    let request = TeamRequest::JoinCode {
                        team_id: this.team_id.clone(),
                        request,
                    };
                    let show = show.clone();
                    this.ask(request, move |_, answer| show(answer));
                }
            })
        };
        let (weak, asks, now) = (Rc::downgrade(self), ask.clone(), code.clone());
        new.connect_clicked(move |_| {
            let Some(this) = weak.upgrade() else {
                return;
            };
            if !known.get() {
                asks(JoinCodeRequest::Read);
            } else if now.borrow().is_none() {
                asks(JoinCodeRequest::New);
            } else {
                let asks = asks.clone();
                this.confirm(
                    &gettext("Reset the team code?"),
                    &gettext("Resetting team code will generate a new join code"),
                    &gettext("Reset"),
                    true,
                    Rc::new(move || asks(JoinCodeRequest::New)),
                );
            }
        });
        let weak = Rc::downgrade(self);
        remove.connect_clicked(move |_| {
            if let Some(this) = weak.upgrade() {
                let ask = ask.clone();
                this.confirm(
                    &gettext("Remove the team code?"),
                    &gettext("Nobody can join the team with it any more."),
                    &gettext("Remove"),
                    true,
                    Rc::new(move || ask(JoinCodeRequest::Remove)),
                );
            }
        });
        let request = TeamRequest::JoinCode {
            team_id: self.team_id.clone(),
            request: JoinCodeRequest::Read,
        };
        self.ask(request, move |_, answer| show(answer));
    }

    fn load_tags(self: &Rc<Self>) {
        let request = TeamRequest::Tags {
            team_id: self.team_id.clone(),
        };
        self.ask(request, |this, answer| {
            let Ok(TeamAnswer::Tags(policy, tags)) = answer else {
                say(
                    &this.tag_list,
                    &gettext("Couldn't load the tags. Try again later."),
                );
                return;
            };
            let may_change = policy.may_manage(this.rights.owner, &tags);
            this.create_tag.set_visible(may_change);
            if !policy.enabled() {
                say(
                    &this.tag_list,
                    &gettext("Your organization turned tags off."),
                );
                return;
            }
            if tags.tags.is_empty() {
                say(&this.tag_list, &gettext("This team has no tags yet."));
                return;
            }
            this.tag_list.remove_all();
            for tag in tags.tags {
                this.tag_list.append(&this.tag_row(tag, may_change));
            }
        });
    }

    /// A tag; open, it shows its people and what can be changed.
    fn tag_row(self: &Rc<Self>, tag: TeamTag, may_change: bool) -> adw::ExpanderRow {
        let count = tag.member_count.unwrap_or_default();
        let row = adw::ExpanderRow::builder()
            .title(glib::markup_escape_text(&tag.tag_name))
            .subtitle(trn!(
                "{count} person",
                "{count} people",
                count as usize,
                count = count
            ))
            .build();
        if may_change {
            let button = |icon: &str, label: String| {
                let button = gtk::Button::builder()
                    .icon_name(icon)
                    .tooltip_text(label)
                    .valign(gtk::Align::Center)
                    .css_classes(["flat"])
                    .build();
                row.add_suffix(&button);
                button
            };
            let (weak, of) = (Rc::downgrade(self), tag.clone());
            button("document-edit-symbolic", gettext("Rename Tag")).connect_clicked(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.rename_tag(&of);
                }
            });
            let (weak, of) = (Rc::downgrade(self), tag.clone());
            button("user-trash-symbolic", gettext("Delete Tag")).connect_clicked(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.delete_tag(&of);
                }
            });
        }
        let (weak, loaded) = (Rc::downgrade(self), Rc::new(Cell::new(false)));
        row.connect_expanded_notify(move |row| {
            if let Some(this) = weak.upgrade()
                && row.is_expanded()
                && !loaded.replace(true)
            {
                this.load_tag_people(row, &tag, may_change, loaded.clone());
            }
        });
        row
    }

    /// `loaded` is set back when it fails: opening the tag again asks again.
    fn load_tag_people(
        self: &Rc<Self>,
        row: &adw::ExpanderRow,
        tag: &TeamTag,
        may_change: bool,
        loaded: Rc<Cell<bool>>,
    ) {
        let request = TeamRequest::TagPeople {
            team_id: self.team_id.clone(),
            tag_id: tag.tag_id.clone(),
        };
        let (row, tag) = (row.clone(), tag.clone());
        self.ask(request, move |this, answer| {
            let Ok(TeamAnswer::TagPeople(people)) = answer else {
                loaded.set(false);
                this.toast(&went_wrong());
                return;
            };
            let within: HashSet<String> = people.iter().map(|one| one.user_id.clone()).collect();
            for person in people {
                let members = this.members.borrow();
                let known = members.iter().find(|one| one.user_id == person.user_id);
                let name = person
                    .name
                    .or_else(|| known.map(|known| known.name.clone()))
                    .unwrap_or_else(|| gettext("Unknown"));
                let line = adw::ActionRow::builder()
                    .title(glib::markup_escape_text(&name))
                    .build();
                line.add_prefix(&this.context.avatar(Some(&person.user_id), &name, 24));
                if may_change {
                    let remove = gtk::Button::builder()
                        .icon_name("list-remove-symbolic")
                        .tooltip_text(tr!("Remove {name}", name = name))
                        .valign(gtk::Align::Center)
                        .css_classes(["flat"])
                        .build();
                    let (weak, tag_id) = (Rc::downgrade(&this.clone()), tag.tag_id.clone());
                    remove.connect_clicked(move |_| {
                        if let Some(this) = weak.upgrade() {
                            this.change_tag(TagChange::RemovePeople {
                                tag_id: tag_id.clone(),
                                people: vec![person.user_id.clone()],
                            });
                        }
                    });
                    line.add_suffix(&remove);
                }
                row.add_row(&line);
            }
            if may_change {
                let add = adw::ButtonRow::builder()
                    .title(gettext("Add People…"))
                    .start_icon_name("list-add-symbolic")
                    .build();
                let weak = Rc::downgrade(this);
                add.connect_activated(move |_| {
                    if let Some(this) = weak.upgrade() {
                        this.add_to_tag(&tag, &within);
                    }
                });
                row.add_row(&add);
            }
        });
    }

    fn change_tag(self: &Rc<Self>, change: TagChange) {
        let request = TeamRequest::ChangeTag {
            team_id: self.team_id.clone(),
            change,
        };
        self.ask(request, |this, answer| {
            if let Some(problem) = tag_problem(&answer) {
                this.toast(&problem);
            }
            this.load_tags();
        });
    }

    fn delete_tag(self: &Rc<Self>, tag: &TeamTag) {
        let (weak, tag_id) = (Rc::downgrade(self), tag.tag_id.clone());
        self.confirm(
            &tr!("Delete the tag {tag}?", tag = tag.tag_name),
            &gettext("Nobody can @mention it any more. The people stay in the team."),
            &gettext("Delete Tag"),
            true,
            Rc::new(move || {
                if let Some(this) = weak.upgrade() {
                    this.change_tag(TagChange::Delete {
                        tag_id: tag_id.clone(),
                    });
                }
            }),
        );
    }

    fn rename_tag(self: &Rc<Self>, tag: &TeamTag) {
        let name = adw::EntryRow::builder()
            .title(gettext("Tag name"))
            .text(&tag.tag_name)
            .activates_default(true)
            .build();
        let (tag_id, version) = (tag.tag_id.clone(), tag.version.unwrap_or_default());
        self.tag_form(
            &gettext("Rename Tag"),
            &gettext("Save"),
            Some(name),
            None,
            move |name, _| TagChange::Rename {
                tag_id: tag_id.clone(),
                version,
                name,
            },
        );
    }

    fn new_tag(self: &Rc<Self>) {
        let name = adw::EntryRow::builder().title(gettext("Tag name")).build();
        let people = self.members.borrow().clone();
        self.tag_form(
            &gettext("Create Tag"),
            &gettext("Create"),
            Some(name),
            Some(people),
            |name, people| TagChange::Create { name, people },
        );
    }

    fn add_to_tag(self: &Rc<Self>, tag: &TeamTag, within: &HashSet<String>) {
        let mut people = self.members.borrow().clone();
        people.retain(|person| !within.contains(&person.user_id));
        let (tag_id, tag_name) = (tag.tag_id.clone(), tag.tag_name.clone());
        self.tag_form(
            &tr!("Add People to {tag}", tag = tag.tag_name),
            &gettext("Add"),
            None,
            Some(people),
            move |_, people| TagChange::AddPeople {
                tag_id: tag_id.clone(),
                tag_name: tag_name.clone(),
                people,
            },
        );
    }

    /// The name of a tag, people of the team to pick, or both. Neither may stay empty.
    fn tag_form(
        self: &Rc<Self>,
        title: &str,
        action: &str,
        name: Option<adw::EntryRow>,
        people: Option<Vec<TeamPerson>>,
        change: impl Fn(String, Vec<String>) -> TagChange + 'static,
    ) {
        let alert = adw::AlertDialog::new(Some(title), None);
        alert.add_responses(&[("cancel", &gettext("Cancel")), ("go", action)]);
        alert.set_response_appearance("go", adw::ResponseAppearance::Suggested);
        alert.set_default_response(Some("go"));
        alert.set_close_response("cancel");
        alert.set_response_enabled("go", false);
        let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
        if let Some(name) = &name {
            let list = boxed_list();
            list.append(name);
            content.append(&list);
        }
        let picking = people.is_some();
        let list = boxed_list();
        let mut checks: Vec<(String, gtk::CheckButton)> = Vec::new();
        for person in shown_members(&people.unwrap_or_default(), "") {
            let check = gtk::CheckButton::builder()
                .valign(gtk::Align::Center)
                .build();
            let row = adw::ActionRow::builder()
                .title(glib::markup_escape_text(&person.name))
                .activatable_widget(&check)
                .build();
            row.add_prefix(&check);
            list.append(&row);
            checks.push((person.user_id.clone(), check));
        }
        if picking {
            if checks.is_empty() {
                say(&list, &gettext("Everyone in the team has this tag."));
            }
            content.append(
                &gtk::ScrolledWindow::builder()
                    .hscrollbar_policy(gtk::PolicyType::Never)
                    .propagate_natural_height(true)
                    .max_content_height(280)
                    .child(&list)
                    .build(),
            );
        }
        alert.set_extra_child(Some(&content));
        let checks = Rc::new(checks);
        let filled: Rc<dyn Fn() -> (String, Vec<String>)> = {
            let (name, checks) = (name.as_ref().map(|name| name.downgrade()), checks.clone());
            Rc::new(move || {
                let name = name.as_ref().and_then(|name| name.upgrade());
                let name = name.map(|name| name.text().trim().to_owned());
                let picked = checks.iter().filter(|(_, check)| check.is_active());
                (
                    name.unwrap_or_default(),
                    picked.map(|(id, _)| id.clone()).collect(),
                )
            })
        };
        let named = name.is_some();
        let check: Then = {
            let (alert, filled) = (alert.downgrade(), filled.clone());
            Rc::new(move || {
                if let Some(alert) = alert.upgrade() {
                    let (name, people) = filled();
                    let ready = (!named || !name.is_empty()) && (!picking || !people.is_empty());
                    alert.set_response_enabled("go", ready);
                }
            })
        };
        if let Some(name) = &name {
            let check = check.clone();
            name.connect_changed(move |_| check());
        }
        for (_, button) in checks.iter() {
            let check = Rc::downgrade(&check);
            button.connect_toggled(move |_| {
                if let Some(check) = check.upgrade() {
                    check();
                }
            });
        }
        let weak = Rc::downgrade(self);
        // Holds `check` for the buttons, which know it only weakly: they are kept by it.
        alert.connect_response(None, move |_, response| {
            let _ = &check;
            if let Some(this) = weak.upgrade().filter(|_| response == "go") {
                let (name, people) = filled();
                this.change_tag(change(name, people));
            }
        });
        alert.present(Some(&self.dialog));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn person(name: &str, owner: bool) -> TeamPerson {
        TeamPerson {
            user_id: name.to_lowercase(),
            name: name.to_owned(),
            email: Some(format!("{}@example.com", name.to_lowercase())),
            owner,
            guest: false,
        }
    }

    #[test]
    fn owners_come_first_and_the_search_takes_names_and_addresses() {
        let team = [
            person("Zoe", true),
            person("mia", false),
            person("Ben", false),
        ];
        let names = |query: &str| -> Vec<String> {
            let shown = shown_members(&team, query);
            shown.iter().map(|person| person.name.clone()).collect()
        };
        assert_eq!(names(""), ["Zoe", "Ben", "mia"]);
        assert_eq!(names("MIA@"), ["mia"]);
        assert!(names("nobody").is_empty());
    }

    #[test]
    fn only_a_taken_change_of_a_tag_says_nothing() {
        assert_eq!(
            tag_problem(&Ok(TeamAnswer::Tag(TagOutcome::Done(None)))),
            None
        );
        assert!(tag_problem(&Ok(TeamAnswer::Tag(TagOutcome::NameTaken))).is_some());
        assert!(tag_problem(&Err("offline".to_owned())).is_some());
    }
}
