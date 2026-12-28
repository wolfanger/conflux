//! Teams' "Schedule out of office" (Microsoft support: "Schedule an out of office status in
//! Microsoft Teams"): automatic replies on or off, the reply to your organization, replies
//! outside it to your contacts or every external sender, and a time period. They are Outlook's
//! automatic replies in your mailbox (`Command::LoadAutomaticReplies`,
//! `Command::SetAutomaticReplies`); Teams shows you Out of office while they are sent.
//! Opened from Preferences › General and the status menu.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use chrono::{DateTime, Local, NaiveDate, NaiveTime, Utc};
use gtk::glib;

use super::Ctx;
use crate::backend::Command;
use crate::format::{self, Clock};
use crate::i18n::gettext;
use crate::out_of_office::{self, Audience, AutomaticReplies, Form};

pub fn title() -> String {
    gettext("Schedule Out of Office")
}

fn saved() -> String {
    gettext("Automatic replies saved")
}

/// Called when a field of the form changes.
type Changed = Rc<dyn Fn()>;

/// A date button with a calendar and a list of times, for the start or the end.
struct Moment {
    row: adw::ActionRow,
    date: Rc<Cell<NaiveDate>>,
    date_label: gtk::Label,
    picker: gtk::Calendar,
    times: RefCell<Vec<NaiveTime>>,
    time: gtk::DropDown,
}

impl Moment {
    /// `start`: the start of the Out of Office time, else its end.
    fn new(start: bool, changed: Changed) -> Rc<Moment> {
        let (title, date_tooltip, time_tooltip) = if start {
            (
                gettext("Start"),
                gettext("Start Date"),
                gettext("Start Time"),
            )
        } else {
            (gettext("End"), gettext("End Date"), gettext("End Time"))
        };
        let date_label = gtk::Label::new(None);
        let picker = gtk::Calendar::new();
        let date_button = gtk::MenuButton::builder()
            .child(&date_label)
            .valign(gtk::Align::Center)
            .popover(&gtk::Popover::builder().child(&picker).build())
            .tooltip_text(date_tooltip)
            .build();
        let time = gtk::DropDown::builder()
            .valign(gtk::Align::Center)
            .tooltip_text(time_tooltip)
            .build();
        let row = adw::ActionRow::builder().title(&title).build();
        row.add_suffix(&date_button);
        row.add_suffix(&time);
        let moment = Rc::new(Moment {
            row,
            date: Rc::new(Cell::new(NaiveDate::default())),
            date_label,
            picker,
            times: RefCell::default(),
            time,
        });
        {
            let (weak, date_button) = (Rc::downgrade(&moment), date_button.downgrade());
            let changed = changed.clone();
            moment.picker.connect_day_selected(move |picker| {
                let picked = picker.date();
                let (Some(moment), Some(day)) = (
                    weak.upgrade(),
                    NaiveDate::from_ymd_opt(
                        picked.year(),
                        picked.month() as u32,
                        picked.day_of_month() as u32,
                    ),
                ) else {
                    return;
                };
                if moment.date.replace(day) != day {
                    moment.date_label.set_label(&format::day_with_year(day));
                    changed();
                }
                if let Some(date_button) = date_button.upgrade() {
                    date_button.popdown();
                }
            });
        }
        moment.time.connect_selected_notify(move |_| changed());
        moment
    }

    /// Shows `at` in the computer's zone. A time between the half hours (set in Outlook) joins
    /// the list, so it is kept as it is.
    fn set(&self, at: DateTime<Utc>) {
        let (date, time) = out_of_office::shown(at, &Local);
        let local = date.and_time(time);
        self.date.set(local.date());
        self.date_label
            .set_label(&format::day_with_year(local.date()));
        super::calendar::select_day(&self.picker, local.date());
        let mut times = crate::calendar::time_choices();
        if !times.contains(&local.time()) {
            times.push(local.time());
            times.sort();
        }
        let clock = Clock::current();
        let labels: Vec<String> = times.iter().map(|time| clock.time(*time)).collect();
        let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
        let selected = times.iter().position(|time| *time == local.time());
        *self.times.borrow_mut() = times;
        self.time.set_model(Some(&gtk::StringList::new(&labels)));
        self.time.set_selected(selected.unwrap_or(0) as u32);
    }

    fn value(&self) -> (NaiveDate, NaiveTime) {
        let time = self
            .times
            .borrow()
            .get(self.time.selected() as usize)
            .copied()
            .unwrap_or(NaiveTime::MIN);
        (self.date.get(), time)
    }
}

/// A text field of a few lines for a message, with its frame.
pub(super) fn message_view(label: &str) -> (gtk::TextView, gtk::Frame) {
    let view = gtk::TextView::builder()
        .wrap_mode(gtk::WrapMode::WordChar)
        .accepts_tab(false)
        .top_margin(12)
        .bottom_margin(12)
        .left_margin(12)
        .right_margin(12)
        .height_request(96)
        .build();
    view.update_property(&[gtk::accessible::Property::Label(label)]);
    let frame = gtk::Frame::builder()
        .child(&view)
        .css_classes(["view"])
        .build();
    (view, frame)
}

/// A reply that is needed: the group says so, its box gets the error colour and screen readers
/// hear it as the box's description.
fn mark_missing(group: &adw::PreferencesGroup, view: &gtk::TextView, problem: Option<&str>) {
    let problem = problem.map(gettext);
    let problem = problem.as_deref();
    group.set_description(problem);
    let frame = view.parent();
    match problem {
        Some(problem) => {
            if let Some(frame) = &frame {
                frame.add_css_class("error");
            }
            view.update_property(&[gtk::accessible::Property::Description(problem)]);
        }
        None => {
            if let Some(frame) = &frame {
                frame.remove_css_class("error");
            }
            view.reset_property(gtk::AccessibleProperty::Description);
        }
    }
}

fn text_of(view: &gtk::TextView) -> String {
    let buffer = view.buffer();
    buffer
        .text(&buffer.start_iter(), &buffer.end_iter(), false)
        .to_string()
}

/// The form's widgets and the setting they were filled from.
struct Dialog {
    context: Ctx,
    dialog: adw::Dialog,
    toasts: adw::ToastOverlay,
    stack: gtk::Stack,
    failed: adw::StatusPage,
    cancel: gtk::Button,
    save: gtk::Button,
    save_content: gtk::Stack,
    on: adw::SwitchRow,
    inside: adw::PreferencesGroup,
    internal: gtk::TextView,
    external_on: adw::SwitchRow,
    audience: adw::ComboRow,
    external: gtk::TextView,
    external_group: adw::PreferencesGroup,
    scheduled: adw::SwitchRow,
    start: Rc<Moment>,
    end: Rc<Moment>,
    details: Vec<gtk::Widget>,
    loaded: RefCell<Option<AutomaticReplies>>,
    saving: Cell<bool>,
    /// The toast shown where the dialog was opened from once it closes after a save.
    done: Rc<dyn Fn(&str)>,
}

/// Opens the dialog over `parent` and reads the setting. `done` shows the saved toast where the
/// dialog was opened from.
pub fn show(parent: &impl IsA<gtk::Widget>, context: &Ctx, done: Rc<dyn Fn(&str)>) {
    let this = build(context, done);
    // The dialog keeps its state until it closes; its handlers hold it weakly.
    let keep = RefCell::new(Some(this.clone()));
    this.dialog.connect_closed(move |_| {
        keep.borrow_mut().take();
    });
    this.dialog.present(Some(parent));
    this.load();
}

fn build(context: &Ctx, done: Rc<dyn Fn(&str)>) -> Rc<Dialog> {
    let dialog = adw::Dialog::builder()
        .title(title())
        .content_width(520)
        .content_height(720)
        .build();
    let cancel = gtk::Button::builder().label(gettext("Cancel")).build();
    // The spinner takes the label's place while saving, in a button of the same size.
    let save_content = gtk::Stack::new();
    save_content.add_named(
        &gtk::Label::new(Some(gettext("Save").as_str())),
        Some("label"),
    );
    save_content.add_named(&adw::Spinner::new(), Some("spinner"));
    let save = gtk::Button::builder()
        .child(&save_content)
        .css_classes(["suggested-action"])
        .sensitive(false)
        .build();
    let header = adw::HeaderBar::builder()
        .show_start_title_buttons(false)
        .show_end_title_buttons(false)
        .build();
    header.pack_start(&cancel);
    header.pack_end(&save);

    let on = adw::SwitchRow::builder()
        .title(gettext("Turn On Automatic Replies"))
        .build();
    let main = adw::PreferencesGroup::builder()
        .description(gettext("Replies go to people who message or email you, and Teams shows you as out of office while they are on."))
        .build();
    main.add(&on);

    let (internal, internal_frame) = message_view(&gettext("Reply in Your Organization"));
    let inside = adw::PreferencesGroup::builder()
        .title(gettext("Reply in Your Organization"))
        .build();
    inside.add(&internal_frame);

    let external_on = adw::SwitchRow::builder()
        .title(gettext("Send Replies Outside My Organization"))
        .build();
    let audience = adw::ComboRow::builder()
        .title(gettext("Send To"))
        .model(&gtk::StringList::new(
            &Audience::ALL
                .map(|audience| audience.label())
                .each_ref()
                .map(String::as_str),
        ))
        .build();
    let (external, external_frame) = message_view(&gettext("Reply Outside Your Organization"));
    let outside = adw::PreferencesGroup::builder()
        .title(gettext("Outside Your Organization"))
        .build();
    outside.add(&external_on);
    outside.add(&audience);
    let outside_reply = adw::PreferencesGroup::builder()
        .title(gettext("Reply Outside Your Organization"))
        .build();
    outside_reply.add(&external_frame);
    // Teams leaves the outside reply to you (copy and paste); this copies it in one click.
    let copy_reply = gtk::Button::builder()
        .label(gettext("Copy Reply"))
        .tooltip_text(gettext("Copy the reply in your organization"))
        .valign(gtk::Align::Center)
        .css_classes(["flat"])
        .build();
    outside_reply.set_header_suffix(Some(&copy_reply));

    let scheduled = adw::SwitchRow::builder()
        .title(gettext("Send Replies Only During a Time Period"))
        .build();
    let period = adw::PreferencesGroup::builder()
        .title(gettext("Time Period"))
        .build();
    period.add(&scheduled);

    let page = adw::PreferencesPage::new();
    page.add(&main);
    page.add(&inside);
    page.add(&outside);
    page.add(&outside_reply);
    page.add(&period);

    let loading = adw::StatusPage::builder()
        .title(gettext("Reading Automatic Replies…"))
        .child(
            &adw::Spinner::builder()
                .width_request(32)
                .height_request(32)
                .build(),
        )
        .build();
    let retry = gtk::Button::builder()
        .label(gettext("Try Again"))
        .halign(gtk::Align::Center)
        .css_classes(["pill"])
        .build();
    let failed = adw::StatusPage::builder()
        .icon_name("dialog-warning-symbolic")
        .title(gettext("Automatic Replies Could Not Be Read"))
        .child(&retry)
        .build();
    let stack = gtk::Stack::new();
    stack.add_named(&loading, Some("loading"));
    stack.add_named(&failed, Some("failed"));
    stack.add_named(&page, Some("form"));
    let toasts = adw::ToastOverlay::new();
    toasts.set_child(Some(&stack));
    let view = adw::ToolbarView::new();
    view.add_top_bar(&header);
    view.set_content(Some(&toasts));
    dialog.set_child(Some(&view));

    // Filled in once the dialog exists; every change checks the form again.
    let check: Rc<RefCell<Option<Changed>>> = Rc::default();
    let changed: Changed = {
        let check = check.clone();
        Rc::new(move || {
            let check = check.borrow().clone();
            if let Some(check) = check {
                check();
            }
        })
    };
    let start = Moment::new(true, changed.clone());
    let end = Moment::new(false, changed.clone());
    period.add(&start.row);
    period.add(&end.row);

    let details: Vec<gtk::Widget> = vec![
        inside.clone().upcast(),
        outside.clone().upcast(),
        outside_reply.clone().upcast(),
        period.clone().upcast(),
    ];
    let this = Rc::new(Dialog {
        context: context.clone(),
        dialog,
        toasts,
        stack,
        failed,
        cancel: cancel.clone(),
        save,
        save_content,
        on,
        inside: inside.clone(),
        internal,
        external_on,
        audience,
        external,
        external_group: outside_reply,
        scheduled,
        start,
        end,
        details,
        loaded: RefCell::default(),
        saving: Cell::new(false),
        done,
    });
    {
        let weak = Rc::downgrade(&this);
        *check.borrow_mut() = Some(Rc::new(move || {
            if let Some(this) = weak.upgrade() {
                this.refresh();
            }
        }));
    }
    for row in [&this.on, &this.scheduled] {
        let changed = changed.clone();
        row.connect_active_notify(move |_| changed());
    }
    {
        let changed = changed.clone();
        this.external_on.connect_active_notify(move |_| changed());
    }
    {
        let weak = Rc::downgrade(&this);
        copy_reply.connect_clicked(move |_| {
            if let Some(this) = weak.upgrade() {
                this.external.buffer().set_text(&text_of(&this.internal));
            }
        });
    }
    // A reply typed or cleared decides whether the replies can be saved.
    for view in [&this.internal, &this.external] {
        let changed = changed.clone();
        view.buffer().connect_changed(move |_| changed());
    }
    cancel.connect_clicked({
        let dialog = this.dialog.downgrade();
        move |_| {
            if let Some(dialog) = dialog.upgrade() {
                dialog.close();
            }
        }
    });
    {
        let weak = Rc::downgrade(&this);
        this.save.connect_clicked(move |_| {
            if let Some(this) = weak.upgrade() {
                this.save();
            }
        });
    }
    {
        let weak = Rc::downgrade(&this);
        retry.connect_clicked(move |_| {
            if let Some(this) = weak.upgrade() {
                this.load();
            }
        });
    }
    this
}

impl Dialog {
    fn load(self: &Rc<Self>) {
        self.stack.set_visible_child_name("loading");
        self.save.set_sensitive(false);
        let (done, reply) = async_channel::bounded(1);
        self.context
            .backend
            .send(Command::LoadAutomaticReplies { done });
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let answer = reply
                .recv()
                .await
                .unwrap_or_else(|_| Err(crate::backend::automatic_replies_load_failed()));
            let Some(this) = weak.upgrade() else {
                return;
            };
            match answer {
                Ok(replies) => this.fill(replies),
                Err(problem) => {
                    this.failed
                        .set_description(Some(&glib::markup_escape_text(&problem)));
                    this.stack.set_visible_child_name("failed");
                }
            }
        });
    }

    fn fill(&self, replies: AutomaticReplies) {
        self.on.set_active(replies.on);
        self.internal.buffer().set_text(&replies.internal);
        self.external.buffer().set_text(&replies.external);
        self.external_on.set_active(replies.external_on);
        self.audience.set_selected(
            Audience::ALL
                .iter()
                .position(|audience| *audience == replies.audience)
                .unwrap_or(0) as u32,
        );
        self.scheduled.set_active(replies.scheduled);
        self.start.set(replies.start);
        self.end.set(replies.end);
        *self.loaded.borrow_mut() = Some(replies);
        self.stack.set_visible_child_name("form");
        self.refresh();
        self.internal.grab_focus();
    }

    fn form(&self) -> Form {
        Form {
            on: self.on.is_active(),
            internal: text_of(&self.internal),
            external_on: self.external_on.is_active(),
            audience: Audience::ALL
                .get(self.audience.selected() as usize)
                .copied()
                .unwrap_or_default(),
            external: text_of(&self.external),
            scheduled: self.scheduled.is_active(),
            start: self.start.value(),
            end: self.end.value(),
            time_zone: self
                .loaded
                .borrow()
                .as_ref()
                .and_then(|replies| replies.time_zone.clone()),
            stored: self
                .loaded
                .borrow()
                .as_ref()
                .map(|replies| replies.stored.clone())
                .unwrap_or_default(),
        }
    }

    fn checked(&self) -> Option<Result<AutomaticReplies, &'static str>> {
        let kept = self
            .loaded
            .borrow()
            .as_ref()
            .map(|replies| (replies.start, replies.end))?;
        Some(out_of_office::from_form(
            self.form(),
            &Local,
            kept,
            Utc::now(),
        ))
    }

    /// What may be changed follows the switches; a time period that ends before it starts
    /// says so under End and cannot be saved.
    fn refresh(&self) {
        if self.saving.get() {
            return;
        }
        let on = self.on.is_active();
        for widget in &self.details {
            widget.set_sensitive(on);
        }
        let external = self.external_on.is_active();
        self.audience.set_sensitive(external);
        self.external_group.set_sensitive(on && external);
        let scheduled = self.scheduled.is_active();
        self.start.row.set_sensitive(scheduled);
        self.end.row.set_sensitive(scheduled);
        let checked = self.checked();
        let problem = match &checked {
            Some(Err(problem)) => Some(*problem),
            _ => None,
        };
        let missing = |which: &str| problem.filter(|problem| *problem == which);
        let internal = missing(out_of_office::MESSAGE_MISSING);
        let external = missing(out_of_office::EXTERNAL_MISSING);
        mark_missing(&self.inside, &self.internal, internal);
        mark_missing(&self.external_group, &self.external, external);
        let problem = problem.filter(|_| internal.is_none() && external.is_none());
        self.end
            .row
            .set_subtitle(&gettext(problem.unwrap_or_default()));
        if problem.is_some() {
            self.end.row.add_css_class("error");
        } else {
            self.end.row.remove_css_class("error");
        }
        self.save.set_sensitive(matches!(checked, Some(Ok(_))));
    }

    /// While a save runs the dialog stays open (Escape and Cancel too), so its answer is shown.
    fn set_saving(&self, saving: bool) {
        self.saving.set(saving);
        self.dialog.set_can_close(!saving);
        self.cancel.set_sensitive(!saving);
        if saving {
            self.save.set_sensitive(false);
        }
        if let Some(page) = self.stack.child_by_name("form") {
            page.set_sensitive(!saving);
        }
    }

    fn save(self: &Rc<Self>) {
        let Some(Ok(replies)) = self.checked() else {
            return;
        };
        self.set_saving(true);
        self.save_content.set_visible_child_name("spinner");
        self.save
            .update_property(&[gtk::accessible::Property::Label(&gettext("Saving"))]);
        let (done, reply) = async_channel::bounded(1);
        self.context
            .backend
            .send(Command::SetAutomaticReplies { replies, done });
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let answer = reply
                .recv()
                .await
                .unwrap_or_else(|_| Err(crate::backend::automatic_replies_save_failed()));
            let Some(this) = weak.upgrade() else {
                return;
            };
            match answer {
                Ok(()) => {
                    this.dialog.set_can_close(true);
                    this.dialog.close();
                    (this.done)(&saved());
                }
                Err(problem) => {
                    this.set_saving(false);
                    this.save_content.set_visible_child_name("label");
                    this.save
                        .update_property(&[gtk::accessible::Property::Label(&gettext("Save"))]);
                    this.refresh();
                    this.toasts.add_toast(
                        adw::Toast::builder()
                            .title(&problem)
                            .use_markup(false)
                            .build(),
                    );
                }
            }
        });
    }
}
