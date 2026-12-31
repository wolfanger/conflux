//! The small dialogs of teams and channels: create, join, edit, archive, leave and delete.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};
use store::SidebarTeam;
use teams_core::{
    ChannelPrivacy, MAX_CHANNEL_DESCRIPTION_LENGTH, MAX_CHANNEL_NAME_LENGTH, MAX_TEAM_NAME_LENGTH,
    TeamChange, TeamPrivacy,
};

use super::{Channel, ask_then, failed, toast};
use crate::backend::teams::{TeamAnswer, TeamRequest};
use crate::i18n::{gettext, tr};
use crate::ui::Ctx;

const FORBIDDEN_CHARACTERS: &[char] = &[
    '~', '#', '%', '&', '*', '{', '}', '+', '/', '\\', ':', '<', '>', '?', '|', '\'', '"', ',',
];

/// Why Teams would refuse this channel name.
pub fn channel_name_problem(raw: &str) -> Option<String> {
    let name = raw.trim();
    if name.chars().count() > MAX_CHANNEL_NAME_LENGTH {
        return Some(gettext("Channel names can have up to 50 characters."));
    }
    if name.contains(FORBIDDEN_CHARACTERS) || name.contains("..") {
        return Some(gettext(
            "Channel names can't contain ~ # % & * { } + / \\ : < > ? | ' \" , or ..",
        ));
    }
    if name.starts_with(['_', '.']) || name.ends_with('.') {
        return Some(gettext(
            "Channel names can't start with _ or . and can't end with .",
        ));
    }
    None
}

/// Why Teams would refuse this team name.
pub fn team_name_problem(raw: &str) -> Option<String> {
    let name = raw.trim();
    if name.chars().count() > MAX_TEAM_NAME_LENGTH {
        return Some(gettext("Team names can have up to 256 characters."));
    }
    let lower = name.to_lowercase();
    if ["http://", "https://", "www."]
        .iter()
        .any(|link| lower.contains(link))
    {
        return Some(gettext("Links are not allowed in the team name"));
    }
    None
}

fn went_wrong() -> String {
    gettext("Something went wrong. Please try again.")
}

/// Whether the form can be sent, or what is wrong with it.
type Ready = dyn Fn() -> Result<bool, String>;

/// A dialog with rows, a line for problems and one button that does it.
struct Form {
    dialog: adw::Dialog,
    page: adw::PreferencesPage,
    problem: gtk::Label,
    action: gtk::Button,
    busy: Cell<bool>,
    ready: RefCell<Option<Box<Ready>>>,
}

impl Form {
    fn new(title: &str, action: &str) -> Rc<Form> {
        let page = adw::PreferencesPage::new();
        let problem = gtk::Label::builder()
            .wrap(true)
            .xalign(0.0)
            .margin_start(24)
            .margin_end(24)
            .margin_bottom(18)
            .visible(false)
            .css_classes(["error"])
            .accessible_role(gtk::AccessibleRole::Alert)
            .build();
        let body = gtk::Box::new(gtk::Orientation::Vertical, 0);
        page.set_vexpand(true);
        body.append(&page);
        body.append(&problem);
        let action = gtk::Button::builder()
            .label(action)
            .css_classes(["suggested-action"])
            .build();
        let cancel = gtk::Button::with_label(&gettext("Cancel"));
        let header = adw::HeaderBar::builder()
            .show_start_title_buttons(false)
            .show_end_title_buttons(false)
            .build();
        header.pack_start(&cancel);
        header.pack_end(&action);
        let view = adw::ToolbarView::new();
        view.add_top_bar(&header);
        view.set_content(Some(&body));
        let dialog = adw::Dialog::builder()
            .title(title)
            .child(&view)
            .content_width(460)
            .default_widget(&action)
            .build();
        let closing = dialog.downgrade();
        cancel.connect_clicked(move |_| {
            if let Some(dialog) = closing.upgrade() {
                dialog.close();
            }
        });
        Rc::new(Form {
            dialog,
            page,
            problem,
            action,
            busy: Cell::new(false),
            ready: RefCell::default(),
        })
    }

    fn group(&self, title: &str) -> adw::PreferencesGroup {
        let group = adw::PreferencesGroup::builder().title(title).build();
        self.page.add(&group);
        group
    }

    fn say(&self, problem: Option<&str>) {
        self.problem.set_label(problem.unwrap_or_default());
        self.problem.set_visible(problem.is_some());
    }

    /// `ready`: whether it can be done now, or what is wrong with what was typed.
    fn set_ready(self: &Rc<Self>, ready: impl Fn() -> Result<bool, String> + 'static) {
        self.ready.replace(Some(Box::new(ready)));
        self.check();
    }

    fn check(&self) {
        let ready = match self.ready.borrow().as_ref() {
            Some(ready) => ready(),
            None => Ok(true),
        };
        self.say(ready.as_ref().err().map(String::as_str));
        let on = !self.busy.get() && ready.unwrap_or(false);
        self.action.set_sensitive(on);
    }

    fn checks(self: &Rc<Self>, row: &impl IsA<gtk::Editable>) {
        let form = Rc::downgrade(self);
        row.connect_changed(move |_| {
            if let Some(form) = form.upgrade() {
                form.check();
            }
        });
    }

    /// The dialog keeps the form while it is open; its button knows it only weakly.
    fn keep(self: &Rc<Self>) {
        let kept = RefCell::new(Some(self.clone()));
        self.dialog.connect_closed(move |_| {
            kept.take();
        });
    }

    /// Sends what `request` makes of the form; `done` closes it, or says what is wrong.
    fn connect(
        self: &Rc<Self>,
        context: &Ctx,
        request: impl Fn() -> Option<TeamRequest> + 'static,
        done: impl Fn(Result<TeamAnswer, String>) -> Result<(), String> + 'static,
    ) {
        let (weak, context, done) = (Rc::downgrade(self), context.clone(), Rc::new(done));
        self.action.connect_clicked(move |_| {
            let Some(form) = weak.upgrade() else {
                return;
            };
            let Some(request) = request() else {
                form.dialog.close();
                return;
            };
            form.busy.set(true);
            form.check();
            let (form, done) = (form.clone(), done.clone());
            ask_then(&context, request, move |answer| {
                form.busy.set(false);
                form.check();
                match done(answer) {
                    Ok(()) => {
                        form.dialog.close();
                    }
                    Err(problem) => form.say(Some(&problem)),
                }
            });
        });
        self.keep();
    }
}

fn entry(title: &str, text: &str) -> adw::EntryRow {
    adw::EntryRow::builder()
        .title(title)
        .text(text)
        .activates_default(true)
        .build()
}

fn changed(row: &adw::EntryRow, before: &str) -> Option<String> {
    let text = row.text().trim().to_owned();
    (text != before.trim()).then_some(text)
}

fn too_long(description: &adw::EntryRow) -> bool {
    description.text().chars().count() > MAX_CHANNEL_DESCRIPTION_LENGTH
}

/// Rows of which one is chosen.
fn choice(
    group: &adw::PreferencesGroup,
    options: &[(String, String)],
    selected: usize,
) -> Vec<gtk::CheckButton> {
    let mut checks: Vec<gtk::CheckButton> = Vec::new();
    for (index, (title, subtitle)) in options.iter().enumerate() {
        let check = gtk::CheckButton::builder()
            .valign(gtk::Align::Center)
            .active(index == selected)
            .build();
        check.set_group(checks.first());
        let row = adw::ActionRow::builder()
            .title(glib::markup_escape_text(title))
            .subtitle(glib::markup_escape_text(subtitle))
            .activatable_widget(&check)
            .build();
        row.add_prefix(&check);
        group.add(&row);
        checks.push(check);
    }
    checks
}

fn privacy_choice(form: &Form, title: &str, privacy: Option<TeamPrivacy>) -> gtk::CheckButton {
    let group = form.group(title);
    let options = [
        (
            gettext("Private"),
            gettext("People need permission to join"),
        ),
        (
            gettext("Public"),
            gettext("Anyone in your organization can join"),
        ),
    ];
    let selected = usize::from(privacy == Some(TeamPrivacy::Public));
    let checks = choice(&group, &options, selected);
    checks[1].clone()
}

fn privacy_of(public: &gtk::CheckButton) -> TeamPrivacy {
    if public.is_active() {
        TeamPrivacy::Public
    } else {
        TeamPrivacy::Private
    }
}

pub fn create_team(context: &Ctx, near: &gtk::Widget) {
    let form = Form::new(&gettext("Create a Team"), &gettext("Create"));
    let group = form.group("");
    let name = entry(&gettext("Team name"), "");
    let description = entry(&gettext("Description"), "");
    group.add(&name);
    group.add(&description);
    let public = privacy_choice(&form, &gettext("What kind of team will this be?"), None);
    form.checks(&name);
    form.dialog.set_focus(Some(&name));
    let typed = name.clone();
    form.set_ready(move || match team_name_problem(&typed.text()) {
        Some(problem) => Err(problem),
        None => Ok(!typed.text().trim().is_empty()),
    });
    let title = name.clone();
    form.connect(
        context,
        move || {
            Some(TeamRequest::Create {
                name: name.text().trim().to_owned(),
                description: description.text().trim().to_owned(),
                privacy: privacy_of(&public),
            })
        },
        {
            let near = near.clone();
            move |answer| match answer {
                Ok(TeamAnswer::Done) => {
                    toast(
                        &near,
                        &tr!(
                            "The {team} team has been created. It shows up in the list soon.",
                            team = title.text().trim()
                        ),
                    );
                    Ok(())
                }
                Ok(TeamAnswer::NotAllowed) => {
                    Err(gettext("You don't have permissions to create a team"))
                }
                Ok(TeamAnswer::NameRefused) => Err(gettext(
                    "Team couldn't be created with the name you chose. Try again with a different team name.",
                )),
                Ok(TeamAnswer::LimitReached) => Err(gettext(
                    "The team wasn't created because you've already reached your limit on teams allowed.",
                )),
                other => {
                    failed("team not created", &other);
                    Err(gettext(
                        "We ran into a problem creating your team. Try again.",
                    ))
                }
            }
        },
    );
    form.dialog.present(Some(near));
}

pub fn edit_team(context: &Ctx, near: &gtk::Widget, team: &SidebarTeam) {
    let (context, near) = (context.clone(), near.clone());
    let (id, before) = (team.team.id.clone(), team.team.name.clone());
    let request = TeamRequest::Details {
        team_id: id.clone(),
    };
    ask_then(&context.clone(), request, move |answer| {
        let Ok(TeamAnswer::Details {
            description: text,
            privacy,
        }) = answer
        else {
            failed("team not read", &answer);
            toast(&near, &went_wrong());
            return;
        };
        let form = Form::new(&gettext("Edit Team"), &gettext("Save"));
        let group = form.group("");
        let name = entry(&gettext("Team name"), &before);
        group.add(&name);
        // What could not be read is not offered: saving it would overwrite what is there.
        let description = text.as_deref().map(|text| {
            let row = entry(&gettext("Description"), text);
            group.add(&row);
            row
        });
        let public =
            privacy.map(|privacy| privacy_choice(&form, &gettext("Privacy"), Some(privacy)));
        form.checks(&name);
        form.dialog.set_focus(Some(&name));
        let typed = name.clone();
        form.set_ready(move || match team_name_problem(&typed.text()) {
            Some(problem) => Err(problem),
            None => Ok(!typed.text().trim().is_empty()),
        });
        form.connect(
            &context,
            move || {
                let name = changed(&name, &before);
                let description = description
                    .as_ref()
                    .zip(text.as_deref())
                    .and_then(|(row, before)| changed(row, before));
                let chosen = public.as_ref().map(privacy_of);
                let privacy = chosen.filter(|chosen| Some(*chosen) != privacy);
                if name.is_none() && description.is_none() && privacy.is_none() {
                    return None;
                }
                Some(TeamRequest::Change {
                    team_id: id.clone(),
                    change: TeamChange::Edit {
                        check_name: name.is_some(),
                        name,
                        description,
                        privacy,
                    },
                })
            },
            move |answer| match answer {
                Ok(TeamAnswer::Done) => Ok(()),
                other => {
                    failed("team not changed", &other);
                    Err(went_wrong())
                }
            },
        );
        form.dialog.present(Some(&near));
    });
}

pub fn change_picture(context: &Ctx, near: &gtk::Widget, team_id: &str) {
    let filter = gtk::FileFilter::new();
    filter.set_name(Some(&gettext("Pictures")));
    for kind in ["image/png", "image/jpeg", "image/webp", "image/gif"] {
        filter.add_mime_type(kind);
    }
    let filters = gio::ListStore::new::<gtk::FileFilter>();
    filters.append(&filter);
    let chooser = gtk::FileDialog::builder()
        .title(gettext("Change Picture"))
        .filters(&filters)
        .build();
    let window = near.root().and_downcast::<gtk::Window>();
    let (context, near, team_id) = (context.clone(), near.clone(), team_id.to_owned());
    glib::spawn_future_local(async move {
        let Ok(file) = chooser.open_future(window.as_ref()).await else {
            return;
        };
        let image = match file.load_bytes_future().await {
            Ok((bytes, _)) => bytes.to_vec(),
            Err(error) => {
                log::warn!("picture not read: {error}");
                toast(&near, &gettext("The picture could not be opened."));
                return;
            }
        };
        let answer = super::ask(&context, TeamRequest::Picture { team_id, image }).await;
        if answer.is_err() {
            failed("team picture not changed", &answer);
            toast(&near, &went_wrong());
        }
    });
}

/// A question with one button that goes on.
fn confirm(
    near: &gtk::Widget,
    title: &str,
    text: &str,
    action: &str,
    extra: Option<&gtk::CheckButton>,
    then: impl Fn() + 'static,
) -> adw::AlertDialog {
    let alert = adw::AlertDialog::new(Some(title), Some(text));
    alert.add_responses(&[("cancel", &gettext("Cancel")), ("go", action)]);
    alert.set_response_appearance("go", adw::ResponseAppearance::Destructive);
    alert.set_default_response(Some("cancel"));
    alert.set_close_response("cancel");
    if let Some(extra) = extra {
        alert.set_extra_child(Some(extra));
    }
    alert.connect_response(Some("go"), move |_, _| then());
    alert.present(Some(near));
    alert
}

/// Sends it; `text` says how it went, if there is something to say.
fn send(
    context: &Ctx,
    near: &gtk::Widget,
    request: TeamRequest,
    text: impl Fn(&Result<TeamAnswer, String>) -> Option<String> + 'static,
) {
    let near = near.clone();
    ask_then(context, request, move |answer| {
        if answer.is_err() {
            failed("team request failed", &answer);
        }
        if let Some(text) = text(&answer) {
            toast(&near, &text);
        }
    });
}

pub fn archive_team(context: &Ctx, near: &gtk::Widget, team: &SidebarTeam) {
    let read_only = gtk::CheckButton::with_label(&gettext(
        "Make the SharePoint site read-only for team members",
    ));
    let (context, parent, id) = (context.clone(), near.clone(), team.team.id.clone());
    let site = read_only.clone();
    confirm(
        near,
        &tr!("Want to archive the {team} team?", team = team.team.name),
        &gettext(
            "This will freeze all team activity, but you'll still be able to remove members and update roles.",
        ),
        &gettext("Archive"),
        Some(&read_only),
        move || {
            let request = TeamRequest::Change {
                team_id: id.clone(),
                change: TeamChange::Archive {
                    read_only_site: site.is_active(),
                },
            };
            send(&context, &parent, request, |answer| {
                Some(match answer {
                    Ok(_) => gettext("Successfully archived team"),
                    Err(_) => gettext(
                        "We couldn't archive your team because something went wrong. Please try again later",
                    ),
                })
            });
        },
    );
}

pub fn restore_team(context: &Ctx, near: &gtk::Widget, team_id: &str) {
    let request = TeamRequest::Change {
        team_id: team_id.to_owned(),
        change: TeamChange::Restore,
    };
    send(context, near, request, |answer| {
        Some(match answer {
            Ok(_) => gettext("Successfully unarchived team"),
            Err(_) => gettext(
                "We couldn't unarchive your team because something went wrong. Please try again later",
            ),
        })
    });
}

pub fn delete_team(context: &Ctx, near: &gtk::Widget, team: &SidebarTeam) {
    let understood =
        gtk::CheckButton::with_label(&gettext("I understand that everything will be deleted"));
    let (context, parent, id) = (context.clone(), near.clone(), team.team.id.clone());
    let alert = confirm(
        near,
        &tr!("Delete the {team} team?", team = team.team.name),
        &gettext("Its channels, conversations and files are deleted for everyone."),
        &gettext("Delete Team"),
        Some(&understood),
        move || {
            let request = TeamRequest::Change {
                team_id: id.clone(),
                change: TeamChange::Delete,
            };
            send(&context, &parent, request, |answer| {
                answer.is_err().then(went_wrong)
            });
        },
    );
    alert.set_response_enabled("go", false);
    let alert = alert.downgrade();
    understood.connect_toggled(move |check| {
        if let Some(alert) = alert.upgrade() {
            alert.set_response_enabled("go", check.is_active());
        }
    });
}

pub fn leave_team(context: &Ctx, near: &gtk::Widget, team: &SidebarTeam) {
    let (context, parent) = (context.clone(), near.clone());
    let (id, name) = (team.team.id.clone(), team.team.name.clone());
    confirm(
        near,
        &tr!("Leave the {team} team?", team = team.team.name),
        "",
        &gettext("Leave"),
        None,
        move || {
            let name = name.clone();
            let request = TeamRequest::Leave {
                team_id: id.clone(),
            };
            send(&context, &parent, request, move |answer| match answer {
                Ok(TeamAnswer::LastOwner) => Some(tr!(
                    "You're the last owner of the {team} team. There has to be at least one other owner for you to leave the team.",
                    team = name
                )),
                Ok(_) => None,
                Err(_) => Some(gettext("Leaving the team failed")),
            });
        },
    );
}

pub fn leave_channel(context: &Ctx, near: &gtk::Widget, channel: &Channel) {
    let (context, parent) = (context.clone(), near.clone());
    let (id, name) = (channel.id.clone(), channel.name.clone());
    confirm(
        near,
        &gettext("Leave Channel?"),
        &tr!(
            "Are you sure you want to leave the channel \"{channel}\"?",
            channel = channel.name
        ),
        &gettext("Leave"),
        None,
        move || {
            let name = name.clone();
            let request = TeamRequest::LeaveChannel {
                channel_id: id.clone(),
            };
            send(&context, &parent, request, move |answer| match answer {
                Ok(TeamAnswer::LastOwner) => Some(tr!(
                    "You're the last owner of the {channel} channel. There has to be at least one other owner for you to leave the channel.",
                    channel = name
                )),
                Ok(_) => None,
                Err(_) => Some(gettext("Something went wrong when you tried to leave.")),
            });
        },
    );
}

pub fn delete_channel(context: &Ctx, near: &gtk::Widget, channel: &Channel) {
    let (context, parent) = (context.clone(), near.clone());
    let (id, name) = (channel.id.clone(), channel.name.clone());
    // The files of a private channel are on a site of its own, which goes with it.
    let text = if channel.kind == super::ChannelKind::Private {
        tr!(
            "Are you sure you want to delete the {channel} channel? All files and conversations will be deleted.",
            channel = channel.name
        )
    } else {
        tr!(
            "Are you sure you want to delete the {channel} channel? All conversations will be deleted.",
            channel = channel.name
        )
    };
    confirm(
        near,
        &gettext("Delete Channel?"),
        &text,
        &gettext("Delete"),
        None,
        move || {
            let name = name.clone();
            let request = TeamRequest::DeleteChannel {
                channel_id: id.clone(),
            };
            send(&context, &parent, request, move |answer| {
                Some(match answer {
                    Ok(_) => tr!("{name} has been deleted", name = name),
                    Err(_) => tr!(
                        "We couldn't delete the {name} channel. Try deleting it again.",
                        name = name
                    ),
                })
            });
        },
    );
}

fn channel_form(
    form: &Rc<Form>,
    name: &str,
    description: Option<&str>,
) -> (adw::EntryRow, Option<adw::EntryRow>) {
    let group = form.group("");
    let name = entry(&gettext("Channel name"), name);
    group.add(&name);
    let description = description.map(|text| {
        let row = entry(&gettext("Description"), text);
        group.add(&row);
        form.checks(&row);
        row
    });
    form.checks(&name);
    form.dialog.set_focus(Some(&name));
    let (typed, text) = (name.clone(), description.clone());
    form.set_ready(move || {
        if let Some(problem) = channel_name_problem(&typed.text()) {
            return Err(problem);
        }
        if text.as_ref().is_some_and(too_long) {
            return Err(gettext("The description is too long."));
        }
        Ok(!typed.text().trim().is_empty())
    });
    (name, description)
}

pub fn create_channel(context: &Ctx, near: &gtk::Widget, team: &SidebarTeam) {
    let form = Form::new(&gettext("Create a Channel"), &gettext("Create"));
    let (name, description) = channel_form(&form, "", Some(""));
    let private = team.rights.add_private_channel.then(|| {
        let group = form.group(&gettext("Channel Type"));
        let options = [
            (
                gettext("Standard"),
                gettext("Everyone on the team has access"),
            ),
            (
                gettext("Private"),
                gettext("Specific teammates have access"),
            ),
        ];
        choice(&group, &options, 0)[1].clone()
    });
    let team_id = team.team.id.clone();
    form.connect(
        context,
        move || {
            let private = private.as_ref().is_some_and(|check| check.is_active());
            Some(TeamRequest::CreateChannel {
                team_id: team_id.clone(),
                name: name.text().trim().to_owned(),
                description: description
                    .as_ref()
                    .map(|row| row.text().trim().to_owned())
                    .unwrap_or_default(),
                privacy: if private {
                    ChannelPrivacy::Private
                } else {
                    ChannelPrivacy::Standard
                },
            })
        },
        |answer| match answer {
            Ok(TeamAnswer::Done) => Ok(()),
            other => {
                failed("channel not created", &other);
                Err(gettext("We couldn't create the channel."))
            }
        },
    );
    form.dialog.present(Some(near));
}

pub fn edit_channel(context: &Ctx, near: &gtk::Widget, channel: &Channel) {
    let (context, near, channel) = (context.clone(), near.clone(), channel.clone());
    let request = TeamRequest::ChannelDescription {
        channel_id: channel.id.clone(),
    };
    ask_then(&context.clone(), request, move |answer| {
        // Without it the name can still be changed.
        let before = match answer {
            Ok(TeamAnswer::Text(text)) => Some(text),
            other => {
                failed("channel description not read", &other);
                None
            }
        };
        let form = Form::new(&gettext("Edit Channel"), &gettext("Save"));
        let (name, description) = channel_form(&form, &channel.name, before.as_deref());
        let threads = channel.rights.layout.then(|| {
            let group = form.group(&gettext("Channel Layout"));
            group.set_description(Some(&gettext(
                "This changes the layout for everyone in this channel.",
            )));
            let options = [
                (
                    gettext("Posts"),
                    gettext("Start a post with a subject. Replies appear below it."),
                ),
                (
                    gettext("Threads"),
                    gettext("Chat at the bottom. Open replies in a side panel."),
                ),
            ];
            choice(&group, &options, usize::from(channel.threaded))[1].clone()
        });
        save_channel(&form, &context, channel, name, description, before, threads);
        form.dialog.present(Some(&near));
    });
}

/// The details first, then the layout: Teams takes them in two steps, and either can fail.
fn save_channel(
    form: &Rc<Form>,
    context: &Ctx,
    channel: Channel,
    name: adw::EntryRow,
    description: Option<adw::EntryRow>,
    before: Option<String>,
    threads: Option<gtk::CheckButton>,
) {
    form.keep();
    let (weak, context) = (Rc::downgrade(form), context.clone());
    // What Teams has taken already, when the second step failed and it is tried again.
    let saved = Rc::new(RefCell::new((channel.name.clone(), before)));
    form.action.connect_clicked(move |_| {
        let Some(form) = weak.upgrade() else {
            return;
        };
        let (old_name, old_description) = saved.borrow().clone();
        let new_name = changed(&name, &old_name);
        let new_description = description
            .as_ref()
            .zip(old_description.as_deref())
            .and_then(|(row, before)| changed(row, before));
        let layout = threads.as_ref().map(|check| check.is_active());
        let layout = layout.filter(|threaded| *threaded != channel.threaded);
        form.busy.set(true);
        form.check();
        let (form, context, saved) = (form.clone(), context.clone(), saved.clone());
        let id = channel.id.clone();
        glib::spawn_future_local(async move {
            let mut problem = None;
            if new_name.is_some() || new_description.is_some() {
                let request = TeamRequest::EditChannel {
                    channel_id: id.clone(),
                    name: new_name.clone(),
                    description: new_description.clone(),
                };
                let answer = super::ask(&context, request).await;
                if answer.is_ok() {
                    let mut saved = saved.borrow_mut();
                    if let Some(name) = new_name {
                        saved.0 = name;
                    }
                    if new_description.is_some() {
                        saved.1 = new_description;
                    }
                } else {
                    failed("channel not changed", &answer);
                    problem = Some(went_wrong());
                }
            }
            if let (None, Some(threaded)) = (&problem, layout) {
                let request = TeamRequest::ChannelLayout {
                    channel_id: id,
                    threaded,
                };
                let answer = super::ask(&context, request).await;
                if answer.is_err() {
                    failed("channel layout not changed", &answer);
                    problem = Some(gettext(
                        "Teams couldn't confirm the layout change. Refresh the channel before trying again.",
                    ));
                }
            }
            form.busy.set(false);
            form.check();
            match problem {
                Some(problem) => form.say(Some(&problem)),
                None => {
                    form.dialog.close();
                }
            }
        });
    });
}

/// Teams you can join, by name or with a code.
pub fn join_team(context: &Ctx, near: &gtk::Widget) {
    let search = gtk::SearchEntry::builder()
        .placeholder_text(gettext("Search teams"))
        .margin_start(12)
        .margin_end(12)
        .margin_top(6)
        .margin_bottom(6)
        .build();
    let page = adw::PreferencesPage::new();
    let code_group = adw::PreferencesGroup::builder()
        .title(gettext("Join a Team with a Code"))
        .build();
    let code = adw::EntryRow::builder()
        .title(gettext("Enter code"))
        .show_apply_button(true)
        .build();
    code_group.add(&code);
    page.add(&code_group);
    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build();
    let status = gtk::Label::builder()
        .wrap(true)
        .margin_top(12)
        .margin_bottom(12)
        .css_classes(["dimmed"])
        .build();
    let found = adw::PreferencesGroup::builder()
        .title(gettext("Teams for You"))
        .build();
    found.add(&status);
    found.add(&list);
    page.add(&found);
    let view = adw::ToolbarView::new();
    view.add_top_bar(&adw::HeaderBar::new());
    view.add_top_bar(&search);
    view.set_content(Some(&page));
    let overlay = adw::ToastOverlay::new();
    overlay.set_child(Some(&view));
    let dialog = adw::Dialog::builder()
        .title(gettext("Join a Team"))
        .child(&overlay)
        .content_width(480)
        .content_height(560)
        .build();

    let (asking, near_dialog) = (context.clone(), overlay.downgrade());
    let closing = dialog.downgrade();
    code.connect_apply(move |code| {
        let text = code.text().trim().to_owned();
        if text.is_empty() {
            return;
        }
        code.set_sensitive(false);
        let (code, near_dialog, closing) = (code.clone(), near_dialog.clone(), closing.clone());
        ask_then(&asking, TeamRequest::JoinByCode(text), move |answer| {
            code.set_sensitive(true);
            if matches!(answer, Ok(TeamAnswer::Done)) {
                if let Some(dialog) = closing.upgrade() {
                    dialog.close();
                }
                return;
            }
            failed("not joined by code", &answer);
            if let Some(near) = near_dialog.upgrade() {
                toast(
                    near.upcast_ref(),
                    &gettext("Couldn't join this team with that code. Double-check the code or try another one."),
                );
            }
        });
    });

    // Only the answer to the last thing typed is shown.
    let turn = Rc::new(Cell::new(0_u32));
    let load: Rc<dyn Fn(String)> = {
        let (context, list, status) = (context.clone(), list.downgrade(), status.downgrade());
        let near = overlay.downgrade();
        Rc::new(move |query: String| {
            turn.set(turn.get() + 1);
            let (mine, turn) = (turn.get(), turn.clone());
            if let Some(status) = status.upgrade() {
                status.set_label(&gettext("Loading teams…"));
                status.set_visible(true);
            }
            let (list, status, near) = (list.clone(), status.clone(), near.clone());
            let searched = !query.is_empty();
            let request = TeamRequest::Joinable(searched.then_some(query));
            let joining = context.clone();
            ask_then(&context, request, move |answer| {
                let (Some(list), Some(status)) = (list.upgrade(), status.upgrade()) else {
                    return;
                };
                if turn.get() != mine {
                    return;
                }
                list.remove_all();
                let teams = match answer {
                    Ok(TeamAnswer::Joinable(teams)) => teams,
                    other => {
                        failed("teams to join not read", &other);
                        status.set_label(&gettext("Couldn't load the teams. Try again later."));
                        list.set_visible(false);
                        return;
                    }
                };
                status.set_visible(teams.is_empty());
                list.set_visible(!teams.is_empty());
                status.set_label(&if searched {
                    gettext("We didn't find any matches.")
                } else {
                    gettext("There are no public teams to suggest right now.")
                });
                for team in teams {
                    list.append(&joinable_row(&joining, &near, team));
                }
            });
        })
    };
    load(String::new());
    search.connect_search_changed(move |search| load(search.text().trim().to_owned()));
    dialog.present(Some(near));
}

fn joinable_row(
    context: &Ctx,
    near: &glib::WeakRef<adw::ToastOverlay>,
    team: teams_core::JoinableTeam,
) -> adw::ActionRow {
    let row = adw::ActionRow::builder()
        .title(glib::markup_escape_text(&team.name))
        .subtitle(glib::markup_escape_text(&team.description))
        .subtitle_lines(2)
        .build();
    row.add_prefix(&adw::Avatar::new(32, Some(&team.name), true));
    let join = gtk::Button::builder()
        .label(gettext("Join"))
        .valign(gtk::Align::Center)
        .build();
    row.add_suffix(&join);
    let (context, near) = (context.clone(), near.clone());
    join.connect_clicked(move |join| {
        join.set_sensitive(false);
        join.set_label(&gettext("Joining…"));
        let (join, near) = (join.clone(), near.clone());
        let request = TeamRequest::Join {
            group_id: team.group_id.clone(),
        };
        ask_then(&context, request, move |answer| {
            if answer.is_ok() {
                join.set_label(&gettext("Joined"));
                return;
            }
            failed("team not joined", &answer);
            join.set_label(&gettext("Join"));
            join.set_sensitive(true);
            if let Some(near) = near.upgrade() {
                toast(
                    near.upcast_ref(),
                    &gettext("Something didn't work. Please try joining the team later."),
                );
            }
        });
    });
    row
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_names_follow_the_teams_rules() {
        for good in ["", "Release plans", "Q3 (2026)", " padded "] {
            assert_eq!(channel_name_problem(good), None, "{good}");
        }
        for bad in ["a/b", "what?", "a..b", "_hidden", ".dot", "dot."] {
            assert!(channel_name_problem(bad).is_some(), "{bad}");
        }
        assert!(channel_name_problem(&"x".repeat(51)).is_some());
        assert!(channel_name_problem(&"x".repeat(50)).is_none());
    }

    #[test]
    fn team_names_are_no_links() {
        assert_eq!(team_name_problem("Platform & Tools"), None);
        assert!(team_name_problem("https://example.com").is_some());
        assert!(team_name_problem("www.example.com").is_some());
        assert!(team_name_problem(&"x".repeat(257)).is_some());
    }
}
