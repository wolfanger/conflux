//! The calendar, as Teams' Calendar app: a sidebar tab with a month to pick days and the coming
//! week's meetings, and a view of a day, the work week, the week or the month. After Rusty Teams'
//! `crates/app/src/views/calendar_view.rs`, `calendar_month.rs` and its agenda; the layout rules
//! are in `crate::calendar`. Meetings remind 5 minutes ahead and at the start with a desktop
//! notification that joins.

mod event;
mod forward;
mod new_meeting;
mod propose_time;
mod when;
pub(crate) use new_meeting::select as select_day;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use chatsvc::CalendarEvent;
use chrono::{DateTime, Datelike, Duration, Local, NaiveDate, NaiveTime, Utc};
use gtk::{gio, glib};

use super::Ctx;
use super::call::CallUi;
use crate::calendar::{self, Span};
use crate::format::{self, Clock};
use crate::i18n::{gettext, pgettext, tr, trn};
use crate::settings::Settings;

/// Height of one hour in the grid.
const HOUR_HEIGHT: i32 = 56;
/// Width of the hour labels left of the grid.
const GUTTER_WIDTH: i32 = 56;
/// Blocks shorter than this still get one line of text.
const MIN_BLOCK_HEIGHT: i32 = 22;
/// Meetings shorter than this show one line.
const SHORT_BLOCK_MINUTES: i64 = 45;
/// A month cell lists this many events, then "+N more".
const MONTH_CELL_EVENTS: usize = 3;
/// Rusty Teams polls the calendar every 5 minutes.
const REFRESH_SECONDS: u32 = 5 * 60;
/// Join buttons, the now line and reminders follow the clock.
const TICK_SECONDS: u32 = 20;

/// The notification of a meeting's reminder.
pub fn notification_id(event: &CalendarEvent) -> String {
    crate::paths::notification_id(&format!("meeting-{}", calendar::reminder_key(event)))
}

type Toast = Box<dyn Fn(&str)>;
type OpenChat = Box<dyn Fn(&str)>;
type ShowView = Box<dyn Fn()>;
/// A day column's children and where they go, shared with its layout.
type ColumnChildren = Rc<RefCell<Vec<Placed>>>;

struct State {
    span: Span,
    start: NaiveDate,
    /// The events of the shown range.
    events: Vec<CalendarEvent>,
    /// Today and the next six days: the agenda and the reminders.
    agenda: Vec<CalendarEvent>,
    request: u64,
    /// Like `request`, for the agenda: a late answer must not bring back what changed since.
    agenda_request: u64,
    reminders: calendar::Reminders,
    /// The grid scrolls to the morning (or now) once per shown range.
    scrolled_for: Option<(Span, NaiveDate)>,
    /// Outlook category names to color presets, read once.
    categories: std::collections::HashMap<String, u8>,
    /// Set while the read runs and once it brought categories; a failed or empty read leaves it
    /// unset, so the next refresh reads again.
    categories_asked: bool,
}

pub struct CalendarUi {
    context: Ctx,
    calls: Rc<CallUi>,
    settings: Rc<RefCell<Settings>>,
    /// The sidebar tab: a month and the agenda.
    pub sidebar: gtk::Widget,
    /// The view with its header bar.
    pub content: gtk::Widget,
    title: adw::WindowTitle,
    /// Previous and Next in the header and in the narrow view's bottom bar.
    previous: [gtk::Button; 2],
    next: [gtk::Button; 2],
    /// What `add_narrow_setters` changes.
    narrow: Narrow,
    spans: adw::ToggleGroup,
    body: gtk::Stack,
    day_names: gtk::Box,
    all_day: gtk::Grid,
    all_day_row: gtk::Box,
    columns: gtk::Box,
    scroller: gtk::ScrolledWindow,
    /// The hours beside the grid.
    hour_labels: Vec<gtk::Label>,
    month: gtk::Grid,
    mini: gtk::Calendar,
    agenda: gtk::Box,
    loading: adw::Spinner,
    state: RefCell<State>,
    shown: Cell<bool>,
    /// A guest org has no calendar for the account: nothing loads.
    available: Cell<bool>,
    /// The now line of today's column, to move it with the clock.
    now_line: RefCell<Option<(glib::WeakRef<gtk::Widget>, ColumnChildren)>>,
    toast: RefCell<Option<Toast>>,
    open_chat: RefCell<Option<OpenChat>>,
    /// Brings the view into sight when the window shows one pane at a time.
    show_view: RefCell<Option<ShowView>>,
}

/// The view in a narrow pane: Today and the arrows go to a bottom bar and New Meeting shows its
/// icon, so the header bar fits from 360 px.
struct Narrow {
    view: adw::ToolbarView,
    today: gtk::Button,
    arrows: gtk::Box,
    new_meeting: gtk::Button,
    new_meeting_icon: gtk::Button,
}

/// A child of a day column and where it goes.
#[derive(Clone)]
pub struct Placed {
    widget: glib::WeakRef<gtk::Widget>,
    place: Place,
}

#[derive(Clone, Copy)]
enum Place {
    Block(calendar::Block),
    Now(i64),
}

impl CalendarUi {
    pub fn new(context: Ctx, calls: Rc<CallUi>, settings: Rc<RefCell<Settings>>) -> Rc<CalendarUi> {
        let today = Local::now().date_naive();
        let span = Span::default();

        // Sidebar tab: the month and the agenda.
        let mini = gtk::Calendar::builder()
            .margin_start(12)
            .margin_end(12)
            .margin_top(6)
            .css_classes(["card", "calendar-mini"])
            .build();
        let agenda = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .margin_start(12)
            .margin_end(12)
            .margin_top(12)
            .margin_bottom(12)
            .build();
        let sidebar_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
        sidebar_box.append(&mini);
        sidebar_box.append(&agenda);
        let sidebar = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&sidebar_box)
            .build();

        // The view: header, view switcher, grid or month.
        let title = adw::WindowTitle::new("", "");
        let header = adw::HeaderBar::builder().title_widget(&title).build();
        // Today and the arrows; a second set sits in the narrow view's bottom bar.
        let navigation = || {
            let today = gtk::Button::builder()
                .label(gettext("Today"))
                .action_name("calendar.today")
                .build();
            let previous = gtk::Button::builder()
                .icon_name("go-previous-symbolic")
                .tooltip_text(gettext("Previous"))
                .action_name("calendar.previous")
                .build();
            let next = gtk::Button::builder()
                .icon_name("go-next-symbolic")
                .tooltip_text(gettext("Next"))
                .action_name("calendar.next")
                .build();
            let arrows = gtk::Box::builder().css_classes(["linked"]).build();
            arrows.append(&previous);
            arrows.append(&next);
            (today, arrows, previous, next)
        };
        let (today_button, arrows, previous, next) = navigation();
        header.pack_start(&today_button);
        header.pack_start(&arrows);
        let (bottom_today, bottom_arrows, bottom_previous, bottom_next) = navigation();
        let bottom_navigation = gtk::Box::builder().spacing(6).build();
        bottom_navigation.append(&bottom_today);
        bottom_navigation.append(&bottom_arrows);
        let bottom_bar = gtk::ActionBar::new();
        bottom_bar.set_center_widget(Some(&bottom_navigation));
        let loading = adw::Spinner::builder().visible(false).build();
        let new_meeting = gtk::Button::builder()
            .label(gettext("New Meeting"))
            .action_name("calendar.new-meeting")
            .css_classes(["suggested-action"])
            .build();
        let new_meeting_icon = gtk::Button::builder()
            .icon_name("list-add-symbolic")
            .tooltip_text(gettext("New Meeting"))
            .action_name("calendar.new-meeting")
            .visible(false)
            .css_classes(["suggested-action"])
            .build();
        header.pack_end(&new_meeting);
        header.pack_end(&new_meeting_icon);
        header.pack_end(
            &gtk::Button::builder()
                .icon_name("camera-web-symbolic")
                .tooltip_text(gettext("Meet Now"))
                .action_name("calendar.meet-now")
                .build(),
        );
        header.pack_end(&loading);
        let spans = adw::ToggleGroup::builder()
            .halign(gtk::Align::Center)
            .margin_bottom(6)
            .build();
        for span in Span::ALL {
            spans.add(
                adw::Toggle::builder()
                    .name(span.id())
                    .label(span.label())
                    .build(),
            );
        }
        spans.set_active_name(Some(span.id()));

        let day_names = gtk::Box::builder().homogeneous(true).hexpand(true).build();
        let names_row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        let names_gutter = gtk::Box::builder().width_request(GUTTER_WIDTH).build();
        names_row.append(&names_gutter);
        names_row.append(&day_names);
        let all_day = gtk::Grid::builder()
            .column_homogeneous(true)
            .row_spacing(2)
            .column_spacing(2)
            .hexpand(true)
            .build();
        let all_day_row = gtk::Box::builder()
            .css_classes(["calendar-all-day"])
            .build();
        // As narrow as its longest word.
        let all_day_label = gtk::Label::builder()
            // Translators: beside the all-day events, in a column as narrow as "12:00": a short
            // word fits best. A longer text goes over several lines.
            .label(pgettext("calendar row", "All day"))
            .width_request(GUTTER_WIDTH)
            .wrap(true)
            .max_width_chars(1)
            .justify(gtk::Justification::Center)
            .css_classes(["caption", "dimmed"])
            .build();
        all_day_row.append(&all_day_label);
        all_day_row.append(&all_day);
        let gutter = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .width_request(GUTTER_WIDTH)
            .build();
        // The days stand under their names whatever the language and the clock need here.
        let gutters = gtk::SizeGroup::new(gtk::SizeGroupMode::Horizontal);
        gutters.add_widget(&names_gutter);
        gutters.add_widget(&all_day_label);
        gutters.add_widget(&gutter);
        let hour_labels: Vec<gtk::Label> = (0..24)
            .map(|_| {
                gtk::Label::builder()
                    .height_request(HOUR_HEIGHT)
                    .valign(gtk::Align::Start)
                    .yalign(0.0)
                    .css_classes(["caption", "dimmed", "calendar-hour"])
                    .build()
            })
            .collect();
        for label in &hour_labels {
            gutter.append(label);
        }
        let columns = gtk::Box::builder().homogeneous(true).hexpand(true).build();
        let grid = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        grid.append(&gutter);
        grid.append(&columns);
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&grid)
            .build();
        let hours = gtk::Box::new(gtk::Orientation::Vertical, 0);
        hours.append(&names_row);
        hours.append(&all_day_row);
        hours.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        hours.append(&scroller);
        let month = gtk::Grid::builder()
            .column_homogeneous(true)
            .row_homogeneous(false)
            .vexpand(true)
            .css_classes(["calendar-month"])
            .build();
        let body = gtk::Stack::new();
        body.add_named(&hours, Some("hours"));
        body.add_named(&month, Some("month"));
        let view = adw::ToolbarView::new();
        view.add_top_bar(&header);
        view.add_top_bar(&spans);
        view.set_content(Some(&body));
        view.add_bottom_bar(&bottom_bar);
        view.set_reveal_bottom_bars(false);

        let this = Rc::new(CalendarUi {
            context,
            calls,
            settings,
            sidebar: sidebar.upcast(),
            content: view.clone().upcast(),
            title,
            previous: [previous, bottom_previous],
            next: [next, bottom_next],
            narrow: Narrow {
                view,
                today: today_button,
                arrows,
                new_meeting,
                new_meeting_icon,
            },
            spans,
            body,
            day_names,
            all_day,
            all_day_row,
            columns,
            scroller,
            hour_labels,
            month,
            mini,
            agenda,
            loading,
            state: RefCell::new(State {
                span,
                start: span.start_for(today),
                events: Vec::new(),
                agenda: Vec::new(),
                request: 0,
                agenda_request: 0,
                reminders: calendar::Reminders::default(),
                scrolled_for: None,
                categories: std::collections::HashMap::new(),
                categories_asked: false,
            }),
            shown: Cell::new(false),
            available: Cell::new(true),
            now_line: RefCell::default(),
            toast: RefCell::default(),
            open_chat: RefCell::default(),
            show_view: RefCell::default(),
        });
        this.add_actions();
        this.connect_signals();
        this.label_hours();
        this.show_range(false);
        this.refresh_agenda();
        this.start_timers();
        this
    }

    /// Lets `breakpoint` switch the view to its narrow header (see `Narrow`).
    pub fn add_narrow_setters(&self, breakpoint: &adw::Breakpoint) {
        let narrow = &self.narrow;
        let (shown, hidden) = (true.to_value(), false.to_value());
        breakpoint.add_setter(&narrow.today, "visible", Some(&hidden));
        breakpoint.add_setter(&narrow.arrows, "visible", Some(&hidden));
        breakpoint.add_setter(&narrow.new_meeting, "visible", Some(&hidden));
        breakpoint.add_setter(&narrow.new_meeting_icon, "visible", Some(&shown));
        breakpoint.add_setter(&narrow.view, "reveal-bottom-bars", Some(&shown));
    }

    pub fn set_toast(&self, toast: impl Fn(&str) + 'static) {
        *self.toast.borrow_mut() = Some(Box::new(toast));
    }

    /// Opens a meeting's chat ("Chat with participants").
    pub fn set_open_chat(&self, open: impl Fn(&str) + 'static) {
        *self.open_chat.borrow_mut() = Some(Box::new(open));
    }

    /// What picking a day in the month does besides showing it: in a narrow window, go to the
    /// view, as a picked chat goes to its conversation.
    pub fn set_show_view(&self, show: impl Fn() + 'static) {
        *self.show_view.borrow_mut() = Some(Box::new(show));
    }

    fn notice(&self, text: &str) {
        if let Some(toast) = self.toast.borrow().as_ref() {
            toast(text);
        }
    }

    fn open_chat(&self, thread_id: &str) {
        if let Some(open) = self.open_chat.borrow().as_ref() {
            open(thread_id);
        }
    }

    /// The view is on screen: load what it shows.
    pub fn set_shown(self: &Rc<Self>, shown: bool) {
        let was = self.shown.replace(shown);
        if shown && !was {
            self.show_range(true);
        }
    }

    pub fn set_available(&self, available: bool) {
        self.available.set(available);
    }

    fn label_hours(&self) {
        let clock = Clock::current();
        for (hour, label) in (0..).zip(&self.hour_labels) {
            label.set_label(&clock.hour(hour));
        }
    }

    /// The clock went from 24 to 12 hours or back.
    pub fn clock_changed(self: &Rc<Self>) {
        self.label_hours();
        self.draw();
        self.draw_agenda();
    }

    /// Reload everything, e.g. once Teams is connected.
    pub fn refresh(self: &Rc<Self>) {
        self.refresh_agenda();
        self.show_range(true);
        let asked = std::mem::replace(&mut self.state.borrow_mut().categories_asked, true);
        if !asked {
            let this = self.clone();
            glib::spawn_future_local(async move {
                // Asked again on the next refresh only after an error: an account without
                // categories answers with none every time.
                let Some(categories) = this.context.backend.category_presets().await else {
                    this.state.borrow_mut().categories_asked = false;
                    return;
                };
                this.state.borrow_mut().categories = categories;
                this.draw();
                this.draw_agenda();
            });
        }
    }

    /// The style classes of a meeting: how it shows you, and its Outlook category color.
    fn classes(&self, event: &CalendarEvent, base: &'static str) -> Vec<&'static str> {
        let mut classes = look_classes(event, base);
        classes.extend(calendar::category_class(
            event,
            &self.state.borrow().categories,
        ));
        classes
    }

    fn add_actions(self: &Rc<Self>) {
        let group = gio::SimpleActionGroup::new();
        let add = |name: &str, run: fn(&Rc<CalendarUi>)| {
            let action = gio::SimpleAction::new(name, None);
            let weak = Rc::downgrade(self);
            action.connect_activate(move |_, _| {
                if let Some(this) = weak.upgrade() {
                    run(&this);
                }
            });
            group.add_action(&action);
        };
        add("today", |this| this.show_date(Local::now().date_naive()));
        add("previous", |this| this.shift(-1));
        add("next", |this| this.shift(1));
        add("new-meeting", |this| this.new_meeting(None));
        add("meet-now", |this| this.meet_now());
        self.content.insert_action_group("calendar", Some(&group));
        self.sidebar.insert_action_group("calendar", Some(&group));
    }

    fn connect_signals(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.spans.connect_active_name_notify(move |spans| {
            let span = spans.active_name().as_deref().and_then(Span::from_id);
            if let (Some(this), Some(span)) = (weak.upgrade(), span) {
                // Set from code with the range already chosen (a month day opens its Day).
                if this.state.borrow().span == span {
                    return;
                }
                let anchor = this.anchor_date();
                {
                    let mut state = this.state.borrow_mut();
                    state.span = span;
                    state.start = span.start_for(anchor);
                }
                this.show_range(true);
            }
        });
        let weak = Rc::downgrade(self);
        self.mini.connect_day_selected(move |mini| {
            if let (Some(this), Some(date)) = (weak.upgrade(), picked_date(mini)) {
                this.show_date(date);
            }
        });
        // A click on a day, or Space on one, is a pick even when the day was already selected,
        // which `day-selected` does not report: the view follows and comes into sight.
        let click = gtk::GestureClick::new();
        let weak = Rc::downgrade(self);
        click.connect_released(move |click, _, x, y| {
            let on_day = click
                .widget()
                .and_then(|mini| mini.pick(x, y, gtk::PickFlags::DEFAULT))
                .is_some_and(|picked| picked.has_css_class("day-number"));
            if on_day && let Some(this) = weak.upgrade() {
                this.day_picked();
            }
        });
        self.mini.add_controller(click);
        let keys = gtk::EventControllerKey::new();
        // Before the month's own handler, which takes Space; the pick follows once it is done.
        // Only on the days: Space on the header's arrows changes the month.
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(self);
        keys.connect_key_pressed(move |keys, key, _, _| {
            let on_days = keys.widget().is_some_and(|mini| mini.has_focus());
            if on_days && matches!(key, gtk::gdk::Key::space | gtk::gdk::Key::KP_Space) {
                let weak = weak.clone();
                glib::idle_add_local_once(move || {
                    if let Some(this) = weak.upgrade() {
                        this.day_picked();
                    }
                });
            }
            glib::Propagation::Proceed
        });
        self.mini.add_controller(keys);
    }

    /// A day picked in the month: the view shows it, also when it was already selected but the
    /// month's arrows moved on since, and comes into sight in a narrow window.
    fn day_picked(self: &Rc<Self>) {
        let Some(date) = picked_date(&self.mini) else {
            return;
        };
        let shown = {
            let state = self.state.borrow();
            state.span.dates(state.start).contains(&date)
        };
        if !shown {
            self.show_date(date);
        }
        if let Some(show) = self.show_view.borrow().as_ref() {
            show();
        }
    }

    fn start_timers(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        glib::timeout_add_seconds_local(TICK_SECONDS, move || {
            let Some(this) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            this.draw_agenda();
            this.move_now_line();
            this.remind();
            glib::ControlFlow::Continue
        });
        let weak = Rc::downgrade(self);
        glib::timeout_add_seconds_local(REFRESH_SECONDS, move || {
            let Some(this) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            this.refresh_agenda();
            if this.shown.get() {
                this.show_range(true);
            }
            glib::ControlFlow::Continue
        });
    }

    /// A date inside the shown range: today when it is shown, else the range's first day.
    fn anchor_date(&self) -> NaiveDate {
        let state = self.state.borrow();
        let today = Local::now().date_naive();
        let dates = state.span.dates(state.start);
        if dates.contains(&today) {
            today
        } else if state.span == Span::Month {
            calendar::month_shown(state.start)
        } else {
            state.start
        }
    }

    pub fn show_date(self: &Rc<Self>, date: NaiveDate) {
        {
            let mut state = self.state.borrow_mut();
            state.start = state.span.start_for(date);
            state.scrolled_for = None;
        }
        self.show_range(true);
    }

    fn show_day(self: &Rc<Self>, date: NaiveDate) {
        {
            let mut state = self.state.borrow_mut();
            state.span = Span::Day;
            state.start = date;
            state.scrolled_for = None;
        }
        self.spans.set_active_name(Some(Span::Day.id()));
        self.show_range(true);
    }

    fn shift(self: &Rc<Self>, steps: i32) {
        {
            let mut state = self.state.borrow_mut();
            state.start = state.span.shifted(state.start, steps);
        }
        self.show_range(true);
    }

    /// Draws the range from the cache, then asks Teams for it when `load`.
    fn show_range(self: &Rc<Self>, load: bool) {
        if !self.available.get() {
            return;
        }
        let (span, start) = {
            let state = self.state.borrow();
            (state.span, state.start)
        };
        let dates = span.dates(start);
        let (from, to) = calendar::dates_range(&dates, &Local);
        self.title.set_title(&span.title(start));
        for previous in &self.previous {
            previous.set_tooltip_text(Some(&span.previous_label()));
        }
        for next in &self.next {
            next.set_tooltip_text(Some(&span.next_label()));
        }
        let cached = self.context.backend.cached_events(from, to);
        let request = {
            let mut state = self.state.borrow_mut();
            state.request += 1;
            if !cached.is_empty() || !load {
                state.events = cached;
            }
            state.request
        };
        self.draw();
        if !load || !self.shown.get() {
            return;
        }
        self.loading.set_visible(true);
        let this = self.clone();
        glib::spawn_future_local(async move {
            let loaded = this.context.backend.load_events(from, to).await;
            if this.state.borrow().request != request {
                return;
            }
            this.loading.set_visible(false);
            match loaded {
                Ok(events) => {
                    this.state.borrow_mut().events = events;
                    this.draw();
                }
                Err(error) => {
                    log::warn!("calendar not loaded: {error}");
                    this.title
                        .set_subtitle(&crate::backend::calendar_load_failed());
                }
            }
        });
    }

    fn refresh_agenda(self: &Rc<Self>) {
        if !self.available.get() {
            return;
        }
        let today = Local::now().date_naive();
        let dates: Vec<NaiveDate> = (0..calendar::AGENDA_DAYS)
            .map(|day| today + Duration::days(day))
            .collect();
        let (from, to) = calendar::dates_range(&dates, &Local);
        let request = {
            let cached = self.context.backend.cached_events(from, to);
            let mut state = self.state.borrow_mut();
            if state.agenda.is_empty() {
                state.agenda = cached;
            }
            state.agenda_request += 1;
            state.agenda_request
        };
        self.draw_agenda();
        let this = self.clone();
        glib::spawn_future_local(async move {
            let loaded = this.context.backend.load_events(from, to).await;
            if this.state.borrow().agenda_request != request {
                return;
            }
            match loaded {
                Ok(events) => {
                    this.state.borrow_mut().agenda = events;
                    this.draw_agenda();
                    this.remind();
                }
                Err(error) => log::debug!("agenda not loaded: {error}"),
            }
        });
    }

    /// After a change (RSVP, delete, new meeting): both lists again.
    fn changed(self: &Rc<Self>) {
        self.refresh_agenda();
        self.show_range(true);
    }

    fn draw(self: &Rc<Self>) {
        self.title.set_subtitle("");
        let (span, start, events) = {
            let state = self.state.borrow();
            (state.span, state.start, state.events.clone())
        };
        let dates = span.dates(start);
        if span.shows_hours() {
            self.draw_hours(&dates, &events);
            self.body.set_visible_child_name("hours");
            self.scroll_to_morning(span, start, &dates);
        } else {
            self.draw_month(start, &dates, &events);
            self.body.set_visible_child_name("month");
        }
    }

    fn draw_hours(self: &Rc<Self>, dates: &[NaiveDate], events: &[CalendarEvent]) {
        clear(&self.day_names);
        clear(&self.all_day);
        clear(&self.columns);
        self.now_line.replace(None);
        let today = Local::now().date_naive();
        let days = calendar::days(events, dates, &Local);
        for day in &days {
            let name = gtk::Label::builder()
                .label(format::capitalized(&format::weekday_and_day(day.date)))
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .css_classes(["calendar-day-name", "heading"])
                .build();
            if day.date == today {
                name.add_css_class("today");
            }
            self.day_names.append(&name);
        }
        let bars = calendar::all_day_bars(&days);
        self.all_day_row.set_visible(!bars.is_empty());
        for bar in &bars {
            let button = self.event_button(&events[bar.event], false);
            self.all_day.attach(
                &button,
                bar.first as i32,
                bar.lane as i32,
                (bar.last - bar.first + 1) as i32,
                1,
            );
        }
        // Keeps the columns of the all-day grid as wide as the days below.
        for column in 0..days.len() {
            self.all_day.attach(
                &gtk::Box::new(gtk::Orientation::Horizontal, 0),
                column as i32,
                99,
                1,
                1,
            );
        }
        for day in &days {
            let column = self.day_column(day, events, day.date == today);
            self.columns.append(&column);
        }
    }

    /// One day of the grid: its meetings side by side where they overlap, the now line, and a
    /// click on free time starts a New meeting there.
    fn day_column(
        self: &Rc<Self>,
        day: &calendar::Day,
        events: &[CalendarEvent],
        today: bool,
    ) -> gtk::Box {
        let placed: Rc<RefCell<Vec<Placed>>> = Rc::default();
        let column = gtk::Box::builder().css_classes(["calendar-column"]).build();
        let layout = DayLayout::new(placed.clone());
        column.set_layout_manager(Some(layout));
        for block in &day.blocks {
            let button = self.event_button(&events[block.event], true);
            column.append(&button);
            placed.borrow_mut().push(Placed {
                widget: button.upcast_ref::<gtk::Widget>().downgrade(),
                place: Place::Block(*block),
            });
        }
        if today {
            let line = gtk::Box::builder().css_classes(["calendar-now"]).build();
            column.append(&line);
            let widget = line.upcast::<gtk::Widget>();
            placed.borrow_mut().push(Placed {
                widget: widget.downgrade(),
                place: Place::Now(calendar::minute_of_day(Utc::now(), &Local)),
            });
            *self.now_line.borrow_mut() = Some((
                column.upcast_ref::<gtk::Widget>().downgrade(),
                placed.clone(),
            ));
        }
        let click = gtk::GestureClick::new();
        let (weak, date) = (Rc::downgrade(self), day.date);
        click.connect_released(move |gesture, _, _, y| {
            gesture.set_state(gtk::EventSequenceState::Claimed);
            if let Some(this) = weak.upgrade() {
                let minute = (y / f64::from(HOUR_HEIGHT) * 60.0) as i64;
                let minute = (minute / calendar::TIME_STEP_MINUTES) * calendar::TIME_STEP_MINUTES;
                let time =
                    NaiveTime::from_hms_opt((minute / 60) as u32 % 24, (minute % 60) as u32, 0);
                this.new_meeting(time.map(|time| date.and_time(time)));
            }
        });
        column.add_controller(click);
        column
    }

    fn move_now_line(&self) {
        let now_line = self.now_line.borrow();
        let Some((column, placed)) = now_line.as_ref() else {
            return;
        };
        for item in placed.borrow_mut().iter_mut() {
            if let Place::Now(minute) = &mut item.place {
                *minute = calendar::minute_of_day(Utc::now(), &Local);
            }
        }
        if let Some(column) = column.upgrade() {
            column.queue_allocate();
        }
    }

    /// Opens a range with today at a third of the height, else at 7:30, as upstream does.
    fn scroll_to_morning(&self, span: Span, start: NaiveDate, dates: &[NaiveDate]) {
        if self.state.borrow().scrolled_for == Some((span, start)) {
            return;
        }
        self.state.borrow_mut().scrolled_for = Some((span, start));
        let today_shown = dates.contains(&Local::now().date_naive());
        let target_minute = if today_shown {
            calendar::minute_of_day(Utc::now(), &Local)
        } else {
            calendar::WORK_START_MINUTE - calendar::WORK_START_LEAD_MINUTES
        };
        let scroller = self.scroller.clone();
        // Set after the grid has its size: a value set during allocation is lost.
        glib::idle_add_local_once(move || {
            let adjustment = scroller.vadjustment();
            let y = target_minute as f64 / 60.0 * f64::from(HOUR_HEIGHT);
            let page = adjustment.page_size();
            let value = if today_shown { y - page / 3.0 } else { y };
            adjustment.set_value(value.clamp(0.0, (adjustment.upper() - page).max(0.0)));
        });
    }

    fn draw_month(
        self: &Rc<Self>,
        start: NaiveDate,
        dates: &[NaiveDate],
        events: &[CalendarEvent],
    ) {
        clear(&self.month);
        let today = Local::now().date_naive();
        let shown_month = calendar::month_shown(start).month();
        for (column, date) in dates.iter().take(7).enumerate() {
            self.month.attach(
                &gtk::Label::builder()
                    .label(format::capitalized(&format::weekday_short(*date)))
                    .ellipsize(gtk::pango::EllipsizeMode::End)
                    .css_classes(["calendar-day-name", "heading"])
                    .build(),
                column as i32,
                0,
                1,
                1,
            );
        }
        let days = calendar::days(events, dates, &Local);
        for (index, day) in days.iter().enumerate() {
            let cell = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(2)
                .vexpand(true)
                .css_classes(["calendar-month-day"])
                .build();
            if day.date.month() != shown_month {
                cell.add_css_class("other-month");
            }
            let number = gtk::Button::builder()
                .label(day.date.day().to_string())
                .halign(gtk::Align::Start)
                .tooltip_text(format::day_long(day.date))
                .css_classes(["flat", "calendar-month-number"])
                .build();
            if day.date == today {
                number.add_css_class("today");
            }
            let (weak, date) = (Rc::downgrade(self), day.date);
            number.connect_clicked(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.show_day(date);
                }
            });
            cell.append(&number);
            let listed: Vec<usize> = day
                .all_day
                .iter()
                .copied()
                .chain(day.blocks.iter().map(|block| block.event))
                .collect();
            for &event in listed.iter().take(MONTH_CELL_EVENTS) {
                cell.append(&self.month_entry(&events[event]));
            }
            if listed.len() > MONTH_CELL_EVENTS {
                let more = gtk::Button::builder()
                    .label(trn!(
                        "+{count} more",
                        "+{count} more",
                        listed.len() - MONTH_CELL_EVENTS,
                        count = listed.len() - MONTH_CELL_EVENTS,
                    ))
                    .halign(gtk::Align::Start)
                    .css_classes(["flat", "caption"])
                    .build();
                let weak = Rc::downgrade(self);
                more.connect_clicked(move |_| {
                    if let Some(this) = weak.upgrade() {
                        this.show_day(date);
                    }
                });
                cell.append(&more);
            }
            self.month
                .attach(&cell, (index % 7) as i32, (index / 7 + 1) as i32, 1, 1);
        }
    }

    fn month_entry(self: &Rc<Self>, event: &CalendarEvent) -> gtk::Button {
        let text = if calendar::is_all_day(event, &Local) {
            calendar::subject(event)
        } else {
            format!(
                "{} {}",
                format::time(event.start, Clock::current()),
                calendar::subject(event)
            )
        };
        let button = gtk::Button::builder()
            .child(
                &gtk::Label::builder()
                    .label(text)
                    .ellipsize(gtk::pango::EllipsizeMode::End)
                    .xalign(0.0)
                    .build(),
            )
            .tooltip_text(tooltip(event))
            .css_classes(self.classes(event, "calendar-month-event"))
            .build();
        self.open_on_click(&button, event);
        button
    }

    fn event_button(self: &Rc<Self>, event: &CalendarEvent, timed: bool) -> gtk::Button {
        let subject = glib::markup_escape_text(&calendar::subject(event));
        // Short meetings have room for one line: the start goes beside the subject.
        let short = (event.end - event.start).num_minutes() < SHORT_BLOCK_MINUTES;
        let markup = if timed && short {
            format!(
                "<b>{subject}</b> <small>{}</small>",
                format::time(event.start, Clock::current())
            )
        } else if timed {
            format!(
                "<b>{subject}</b>\n<small>{}</small>",
                glib::markup_escape_text(&calendar::time_label(event, &Local, Clock::current()))
            )
        } else {
            format!("<b>{subject}</b>")
        };
        let label = gtk::Label::builder()
            .use_markup(true)
            .label(markup)
            .xalign(0.0)
            .yalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build();
        let button = gtk::Button::builder()
            .child(&label)
            .tooltip_text(tooltip(event))
            .overflow(gtk::Overflow::Hidden)
            .css_classes(self.classes(event, "calendar-event"))
            .build();
        if event.end <= Utc::now() {
            button.add_css_class("past");
        }
        self.open_on_click(&button, event);
        button
    }

    fn open_on_click(self: &Rc<Self>, button: &gtk::Button, event: &CalendarEvent) {
        let (weak, event) = (Rc::downgrade(self), event.clone());
        button.connect_clicked(move |_| {
            if let Some(this) = weak.upgrade() {
                this.open_event(&event);
            }
        });
    }

    fn draw_agenda(self: &Rc<Self>) {
        clear(&self.agenda);
        let now = Utc::now();
        let today = Local::now().date_naive();
        let events = self.state.borrow().agenda.clone();
        let days = calendar::agenda(&events, now, &Local);
        if days.is_empty() {
            self.agenda.append(
                &gtk::Label::builder()
                    .label(gettext("No meetings in the next 7 days"))
                    .wrap(true)
                    .css_classes(["dimmed"])
                    .margin_top(12)
                    .build(),
            );
        }
        for (date, indexes) in days {
            self.agenda.append(
                &gtk::Label::builder()
                    .label(calendar::day_heading(date, today))
                    .xalign(0.0)
                    .margin_top(6)
                    .css_classes(["heading"])
                    .build(),
            );
            let list = gtk::ListBox::builder()
                .selection_mode(gtk::SelectionMode::None)
                .css_classes(["boxed-list"])
                .build();
            for index in indexes {
                list.append(&self.agenda_row(&events[index], now));
            }
            self.agenda.append(&list);
        }
    }

    fn agenda_row(self: &Rc<Self>, event: &CalendarEvent, now: DateTime<Utc>) -> adw::ActionRow {
        let detail = calendar::detail(event);
        let time = calendar::time_label(event, &Local, Clock::current());
        let row = adw::ActionRow::builder()
            .title(calendar::subject(event))
            .subtitle(if detail.is_empty() {
                time
            } else {
                tr!("{time} · {detail}", time = time, detail = detail)
            })
            .use_markup(false)
            .title_lines(1)
            .subtitle_lines(1)
            .activatable(true)
            .build();
        // Its Outlook category color, as a bar like the grid's; an empty one keeps the rows'
        // titles in line.
        let categories = &self.state.borrow().categories;
        if !categories.is_empty() {
            let class = calendar::category_class(event, categories).unwrap_or("no-category");
            row.add_prefix(
                &gtk::Box::builder()
                    .width_request(4)
                    .margin_top(12)
                    .margin_bottom(12)
                    .accessible_role(gtk::AccessibleRole::Presentation)
                    .css_classes(["calendar-category", class])
                    .build(),
            );
        }
        if calendar::join_available(event, now) {
            let join = gtk::Button::builder()
                .label(gettext("Join"))
                .valign(gtk::Align::Center)
                .css_classes(["suggested-action"])
                .build();
            let (weak, event) = (Rc::downgrade(self), event.clone());
            join.connect_clicked(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.join(&event);
                }
            });
            row.add_suffix(&join);
        }
        let (weak, event) = (Rc::downgrade(self), event.clone());
        row.connect_activated(move |_| {
            if let Some(this) = weak.upgrade() {
                this.open_event(&event);
            }
        });
        row
    }

    pub fn join(self: &Rc<Self>, event: &CalendarEvent) {
        let joined = calendar::join_url(event).is_some_and(|url| self.calls.join_link(url));
        if !joined {
            self.notice(&gettext("This meeting can't be joined from here"));
        }
    }

    fn open_event(self: &Rc<Self>, event: &CalendarEvent) {
        event::show(self, event);
    }

    fn new_meeting(self: &Rc<Self>, at: Option<chrono::NaiveDateTime>) {
        new_meeting::show(self, at);
    }

    fn meet_now(self: &Rc<Self>) {
        if self.calls.in_call() {
            self.calls.present();
            return;
        }
        let this = self.clone();
        glib::spawn_future_local(async move {
            match this.context.backend.meet_now().await {
                Ok(url) if this.calls.join_link(&url) => {}
                Ok(_) => this.notice(&crate::backend::meet_now_failed()),
                Err(error) => {
                    log::warn!("Meet now failed: {error}");
                    this.notice(&crate::backend::meet_now_failed());
                }
            }
        });
    }

    /// Desktop notifications 5 minutes before and at the start, with Join.
    fn remind(&self) {
        let now = Utc::now();
        let due = {
            let mut state = self.state.borrow_mut();
            let events = state.agenda.clone();
            state
                .reminders
                .due(&events, now)
                .into_iter()
                .map(|(index, phase)| (events[index].clone(), phase))
                .collect::<Vec<_>>()
        };
        if due.is_empty() || !self.settings.borrow().notifications {
            return;
        }
        let Some(app) = gio::Application::default() else {
            return;
        };
        for (event, phase) in due {
            let Some(url) = calendar::join_url(&event) else {
                continue;
            };
            let notification = gio::Notification::new(&calendar::subject(&event));
            notification.set_body(Some(&calendar::reminder_text(
                &event,
                phase,
                now,
                &Local,
                Clock::current(),
            )));
            notification.set_default_action("app.show-calendar");
            notification.add_button_with_target_value(
                &gettext("Join"),
                "app.join-meeting-link",
                Some(&url.to_variant()),
            );
            app.send_notification(Some(&notification_id(&event)), &notification);
        }
    }
}

/// The layout of a day column: as tall as the day, children where `allocate_column` puts them.
mod day_layout {
    use std::cell::RefCell;
    use std::rc::Rc;

    use gtk::glib;
    use gtk::subclass::prelude::*;

    use super::{HOUR_HEIGHT, Placed, allocate_column};

    #[derive(Default)]
    pub struct DayLayout {
        pub placed: RefCell<Rc<RefCell<Vec<Placed>>>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for DayLayout {
        const NAME: &'static str = "ConfluxDayLayout";
        type Type = super::DayLayout;
        type ParentType = gtk::LayoutManager;
    }

    impl ObjectImpl for DayLayout {}

    impl LayoutManagerImpl for DayLayout {
        fn measure(
            &self,
            _widget: &gtk::Widget,
            orientation: gtk::Orientation,
            _for_size: i32,
        ) -> (i32, i32, i32, i32) {
            match orientation {
                gtk::Orientation::Vertical => (HOUR_HEIGHT * 24, HOUR_HEIGHT * 24, -1, -1),
                _ => (24, 120, -1, -1),
            }
        }

        fn allocate(&self, _widget: &gtk::Widget, width: i32, _height: i32, _baseline: i32) {
            allocate_column(&self.placed.borrow().borrow(), width);
        }
    }
}

glib::wrapper! {
    pub struct DayLayout(ObjectSubclass<day_layout::DayLayout>) @extends gtk::LayoutManager;
}

impl DayLayout {
    fn new(placed: Rc<RefCell<Vec<Placed>>>) -> Self {
        let layout: Self = glib::Object::new();
        use gtk::subclass::prelude::ObjectSubclassIsExt;
        *layout.imp().placed.borrow_mut() = placed;
        layout
    }
}

/// Places a day column's children: blocks by their minutes, side by side in their lanes.
fn allocate_column(placed: &[Placed], width: i32) {
    let hour = f64::from(HOUR_HEIGHT);
    for item in placed {
        let Some(widget) = item.widget.upgrade() else {
            continue;
        };
        // GTK wants a measure before every allocation.
        let _ = widget.measure(gtk::Orientation::Horizontal, -1);
        let _ = widget.measure(gtk::Orientation::Vertical, -1);
        let (x, y, w, h) = match item.place {
            Place::Block(block) => {
                let lane_width = f64::from(width) / block.lanes as f64;
                let top = block.start_minute as f64 / 60.0 * hour;
                let bottom = block.end_minute as f64 / 60.0 * hour;
                (
                    (lane_width * block.lane as f64) as i32 + 1,
                    top as i32 + 1,
                    (lane_width as i32 - 3).max(1),
                    ((bottom - top) as i32 - 2).max(MIN_BLOCK_HEIGHT),
                )
            }
            Place::Now(minute) => (0, (minute as f64 / 60.0 * hour) as i32 - 1, width, 2),
        };
        widget.size_allocate(&gtk::Allocation::new(x, y, w, h), -1);
    }
}

/// The day selected in the month.
fn picked_date(mini: &gtk::Calendar) -> Option<NaiveDate> {
    let picked = mini.date();
    NaiveDate::from_ymd_opt(
        picked.year(),
        picked.month() as u32,
        picked.day_of_month() as u32,
    )
}

fn clear(container: &impl IsA<gtk::Widget>) {
    while let Some(child) = container.as_ref().first_child() {
        child.unparent();
    }
}

fn tooltip(event: &CalendarEvent) -> String {
    let mut lines = vec![
        calendar::subject(event),
        calendar::time_label(event, &Local, Clock::current()),
    ];
    let detail = calendar::detail(event);
    if !detail.is_empty() {
        lines.push(detail);
    }
    lines.join("\n")
}

/// The look of an event as in Teams: busy filled, tentative and unanswered striped, free as an
/// outline, out of office in purple.
fn look_classes(event: &CalendarEvent, base: &'static str) -> Vec<&'static str> {
    let mut classes = vec![base];
    classes.push(match event.show_as {
        chatsvc::ShowAs::Free => "free",
        chatsvc::ShowAs::Tentative => "tentative",
        chatsvc::ShowAs::OutOfOffice => "out-of-office",
        chatsvc::ShowAs::Busy | chatsvc::ShowAs::WorkingElsewhere => "busy",
    });
    if event.response == chatsvc::ResponseType::NotResponded {
        classes.push("not-responded");
    }
    if event.cancelled {
        classes.push("cancelled");
    }
    classes
}
