//! The calendar without GTK: which days a view shows, where meetings sit in the week grid, the
//! agenda list, the New meeting form and meeting reminders.
//!
//! Ported from Rusty Teams: `crates/app-call-model/src/{week_grid,agenda,calendar_now}.rs` and
//! `crates/app-state/src/call/{schedule,reminder,week}.rs`. Weeks start on Monday and the work
//! week is Monday to Friday, upstream's defaults. Days are cut at local midnight in the zone
//! passed in (the system's), not at a fixed offset, so a week across a clock change stays right.

use crate::format::{self, Clock};
use crate::i18n::{gettext, pgettext, tr, trn};
use std::collections::{HashMap, HashSet};

use chatsvc::{CalendarEvent, CalendarSource, MonthDay, Repeat, ResponseType, ShowAs};
use chrono::{
    DateTime, Datelike, Duration, Months, NaiveDate, NaiveDateTime, NaiveTime, TimeZone, Timelike,
    Utc, Weekday,
};

pub const MINUTES_PER_DAY: i64 = 24 * 60;
const MONTH_GRID_DAYS: i64 = 42;
/// Join shows up this long before a meeting starts (Teams: 5 minutes).
const JOIN_LEAD_MINUTES: i64 = 5;
/// The agenda lists today and the six days after it.
pub const AGENDA_DAYS: i64 = 7;
/// Length of a new meeting when nothing else sets it (Teams: 30 minutes).
pub const DEFAULT_LENGTH_MINUTES: i64 = 30;
/// Steps of the New meeting time lists.
pub const TIME_STEP_MINUTES: i64 = 30;
/// Where the hour grid opens on a range without today: work start (8:00) minus half an hour.
pub const WORK_START_MINUTE: i64 = 8 * 60;
pub const WORK_START_LEAD_MINUTES: i64 = 30;
/// Reminders: 5 minutes before the start, and once more when it starts (Teams' meeting toasts).
const REMINDER_LEAD_MINUTES: i64 = 5;
const REMINDER_GRACE_MINUTES: i64 = 5;
pub fn no_title() -> String {
    gettext("(No title)")
}

pub fn all_day() -> String {
    gettext("All day")
}

/// What Outlook puts before a cancelled meeting's subject and a colon, in the languages of
/// po/LINGUAS: the organizer's language, not the app's.
const CANCELED_PREFIXES: [&str; 7] = [
    "canceled",
    "cancelled",
    "annullato",
    "annulé",
    "cancelado",
    "cancelada",
    "abgesagt",
];
const WORK_DAYS: [Weekday; 5] = [
    Weekday::Mon,
    Weekday::Tue,
    Weekday::Wed,
    Weekday::Thu,
    Weekday::Fri,
];

/// The calendar's views, as in Teams.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Span {
    Day,
    #[default]
    WorkWeek,
    Week,
    Month,
}

impl Span {
    pub const ALL: [Span; 4] = [Span::Day, Span::WorkWeek, Span::Week, Span::Month];

    pub fn label(self) -> String {
        match self {
            Span::Day => gettext("Day"),
            Span::WorkWeek => gettext("Work Week"),
            Span::Week => gettext("Week"),
            Span::Month => gettext("Month"),
        }
    }

    /// Name for actions and toggles.
    pub fn id(self) -> &'static str {
        match self {
            Span::Day => "day",
            Span::WorkWeek => "work-week",
            Span::Week => "week",
            Span::Month => "month",
        }
    }

    pub fn from_id(id: &str) -> Option<Span> {
        Span::ALL.into_iter().find(|span| span.id() == id)
    }

    pub fn previous_label(self) -> String {
        match self {
            Span::Day => gettext("Go to previous day"),
            Span::WorkWeek | Span::Week => gettext("Go to previous week"),
            Span::Month => gettext("Go to previous month"),
        }
    }

    pub fn next_label(self) -> String {
        match self {
            Span::Day => gettext("Go to next day"),
            Span::WorkWeek | Span::Week => gettext("Go to next week"),
            Span::Month => gettext("Go to next month"),
        }
    }

    /// First date of the range that contains `date`.
    pub fn start_for(self, date: NaiveDate) -> NaiveDate {
        match self {
            Span::Day => date,
            Span::WorkWeek => work_week_for(date),
            Span::Week => week_start(date),
            Span::Month => month_grid_start(date),
        }
    }

    pub fn shifted(self, start: NaiveDate, steps: i32) -> NaiveDate {
        match self {
            Span::Day => start + Duration::days(i64::from(steps)),
            Span::WorkWeek | Span::Week => start + Duration::weeks(i64::from(steps)),
            Span::Month => {
                let month = month_shown(start);
                let moved = if steps >= 0 {
                    month.checked_add_months(Months::new(steps.unsigned_abs()))
                } else {
                    month.checked_sub_months(Months::new(steps.unsigned_abs()))
                };
                month_grid_start(moved.unwrap_or(month))
            }
        }
    }

    /// The dates the view draws, in column order. Work week keeps only work days.
    pub fn dates(self, start: NaiveDate) -> Vec<NaiveDate> {
        let run = |days: i64| (0..days).map(|day| start + Duration::days(day)).collect();
        match self {
            Span::Day => vec![start],
            Span::Week => run(7),
            Span::Month => run(MONTH_GRID_DAYS),
            Span::WorkWeek => (0..7)
                .map(|day| start + Duration::days(day))
                .filter(|date| WORK_DAYS.contains(&date.weekday()))
                .collect(),
        }
    }

    /// The header title: "14–18 December 2026", "Monday, 14 December 2026", "December 2026".
    pub fn title(self, start: NaiveDate) -> String {
        match self {
            Span::Month => format::capitalized(&format::month(month_shown(start))),
            Span::Day => format::capitalized(&format::day_long_with_year(start)),
            _ => {
                let dates = self.dates(start);
                let first = dates.first().copied().unwrap_or(start);
                let last = dates.last().copied().unwrap_or(start);
                range_label(first, last)
            }
        }
    }

    pub fn shows_hours(self) -> bool {
        self != Span::Month
    }
}

fn range_label(first: NaiveDate, last: NaiveDate) -> String {
    if first.year() != last.year() {
        format!(
            "{} – {}",
            format::date_long_with_year(first),
            format::date_long_with_year(last)
        )
    } else if first.month() != last.month() {
        format!(
            "{} – {}",
            format::date_long(first),
            format::date_long_with_year(last)
        )
    } else {
        // Translators: days of one month; {first} is only a number and {last} a whole date,
        // "14–18 December 2026".
        tr!(
            "{first}–{last}",
            first = first.day(),
            last = format::date_long_with_year(last),
        )
    }
}

pub fn week_start(date: NaiveDate) -> NaiveDate {
    date - Duration::days(i64::from(date.weekday().num_days_from_monday()))
}

/// Start of the week Work week shows for `today`: on a weekend, the coming week, as in Teams.
pub fn work_week_for(today: NaiveDate) -> NaiveDate {
    let week = week_start(today);
    let work_left = (0..7)
        .map(|day| week + Duration::days(day))
        .any(|date| date >= today && WORK_DAYS.contains(&date.weekday()));
    if work_left {
        week
    } else {
        week + Duration::weeks(1)
    }
}

fn first_of_month(date: NaiveDate) -> NaiveDate {
    date.with_day(1).unwrap_or(date)
}

pub fn month_grid_start(date: NaiveDate) -> NaiveDate {
    week_start(first_of_month(date))
}

/// The month grid starts up to six days before the 1st, so a week in is always inside the month.
pub fn month_shown(grid_start: NaiveDate) -> NaiveDate {
    first_of_month(grid_start + Duration::weeks(1))
}

/// The instant `date` starts in `zone`; the earlier one when midnight happens twice.
pub fn midnight<Tz: TimeZone>(date: NaiveDate, zone: &Tz) -> DateTime<Utc> {
    let local = date.and_time(NaiveTime::MIN);
    zone.from_local_datetime(&local)
        .earliest()
        // A clock change at midnight: the first moment that exists.
        .or_else(|| {
            zone.from_local_datetime(&(local + Duration::hours(1)))
                .earliest()
        })
        .map_or_else(|| local.and_utc(), |time| time.with_timezone(&Utc))
}

/// UTC range from the first date's midnight to the midnight after the last date.
pub fn dates_range<Tz: TimeZone>(dates: &[NaiveDate], zone: &Tz) -> (DateTime<Utc>, DateTime<Utc>) {
    let first = dates.first().copied().unwrap_or_default();
    let last = dates.last().copied().unwrap_or(first);
    (
        midnight(first, zone),
        midnight(last + Duration::days(1), zone),
    )
}

pub fn local_date<Tz: TimeZone>(at: DateTime<Utc>, zone: &Tz) -> NaiveDate {
    at.with_timezone(zone).date_naive()
}

/// Minutes after local midnight.
pub fn minute_of_day<Tz: TimeZone>(at: DateTime<Utc>, zone: &Tz) -> i64 {
    let time = at.with_timezone(zone).time();
    i64::from(time.hour()) * 60 + i64::from(time.minute())
}

/// Declined meetings leave the calendar, as in Teams.
pub fn shown(event: &CalendarEvent) -> bool {
    event.response != ResponseType::Declined
}

/// All-day events, plus timed ones that cover whole local days (holidays sent as 00:00 to 00:00).
pub fn is_all_day<Tz: TimeZone>(event: &CalendarEvent, zone: &Tz) -> bool {
    if event.all_day {
        return true;
    }
    let start = event.start.with_timezone(zone);
    let end = event.end.with_timezone(zone);
    if start.time() != NaiveTime::MIN || end <= start {
        return false;
    }
    end.time() == NaiveTime::MIN
        || (end.date_naive() > start.date_naive()
            && end.time() >= NaiveTime::from_hms_opt(23, 59, 0).unwrap_or(NaiveTime::MIN))
}

/// The dates an all-day event covers, end excluded. Teams sends a flagged all-day event as
/// midnight in UTC or in the mailbox's zone, which may not be this computer's: a local midnight
/// names the date, else the nearest UTC midnight (Rusty Teams #755). A timed event over whole
/// days covers the local days it touches.
fn all_day_dates<Tz: TimeZone>(event: &CalendarEvent, zone: &Tz) -> (NaiveDate, NaiveDate) {
    let date = |at: DateTime<Utc>| {
        let local = at.with_timezone(zone);
        if local.time() == NaiveTime::MIN || !event.all_day {
            local.date_naive()
        } else {
            (at + Duration::hours(12)).date_naive()
        }
    };
    let first = date(event.start);
    let mut end = date(event.end);
    if !event.all_day
        && event.end.with_timezone(zone).time()
            >= NaiveTime::from_hms_opt(23, 59, 0).unwrap_or_default()
    {
        end += Duration::days(1);
    }
    (first, end.max(first + Duration::days(1)))
}

/// One timed meeting in a day column: its minutes and its lane among overlapping ones.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Block {
    pub event: usize,
    pub start_minute: i64,
    pub end_minute: i64,
    pub lane: usize,
    pub lanes: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Day {
    pub date: NaiveDate,
    /// All-day events (indexes into the events).
    pub all_day: Vec<usize>,
    pub blocks: Vec<Block>,
}

/// Lays `events` out over `dates`: all-day ones per day, timed ones as blocks in lanes.
pub fn days<Tz: TimeZone>(events: &[CalendarEvent], dates: &[NaiveDate], zone: &Tz) -> Vec<Day> {
    dates
        .iter()
        .map(|&date| {
            let (day_start, day_end) = (
                midnight(date, zone),
                midnight(date.succ_opt().unwrap_or(date), zone),
            );
            let mut all_day = Vec::new();
            let mut spans = Vec::new();
            for (index, event) in events.iter().enumerate() {
                if !shown(event) {
                    continue;
                }
                if is_all_day(event, zone) {
                    let (first, end) = all_day_dates(event, zone);
                    if first <= date && date < end {
                        all_day.push(index);
                    }
                    continue;
                }
                if event.end <= day_start || event.start >= day_end {
                    continue;
                }
                // Clock minutes, as the hour labels: on a clock-change day the real minutes
                // since midnight would put a 10:00 meeting in the 11:00 row.
                let start_minute = if event.start > day_start {
                    minute_of_day(event.start, zone)
                } else {
                    0
                };
                let end_minute = if event.end < day_end {
                    minute_of_day(event.end, zone)
                } else {
                    MINUTES_PER_DAY
                };
                // On the day the clock goes back, a meeting across the repeated hour can end at an
                // earlier clock time than it starts: it keeps its real length.
                let end_minute = if end_minute > start_minute {
                    end_minute
                } else {
                    start_minute
                        + (event.end.min(day_end) - event.start.max(day_start)).num_minutes()
                };
                let end_minute = end_minute.min(MINUTES_PER_DAY);
                spans.push((index, start_minute, end_minute.max(start_minute + 1)));
            }
            Day {
                date,
                all_day,
                blocks: lay_out(spans),
            }
        })
        .collect()
}

/// Overlapping meetings share the column side by side: each takes the first free lane, and a
/// cluster of overlaps is as wide as its most crowded moment.
fn lay_out(mut spans: Vec<(usize, i64, i64)>) -> Vec<Block> {
    spans.sort_by_key(|&(index, start, end)| (start, std::cmp::Reverse(end), index));
    let mut blocks: Vec<Block> = Vec::with_capacity(spans.len());
    let mut cluster_start = 0;
    let mut cluster_end = i64::MIN;
    let mut lane_ends: Vec<i64> = Vec::new();
    for (event, start, end) in spans {
        if start >= cluster_end {
            close_cluster(&mut blocks[cluster_start..], lane_ends.len());
            cluster_start = blocks.len();
            lane_ends.clear();
        }
        let lane = match lane_ends.iter().position(|&lane_end| lane_end <= start) {
            Some(free) => {
                lane_ends[free] = end;
                free
            }
            None => {
                lane_ends.push(end);
                lane_ends.len() - 1
            }
        };
        cluster_end = cluster_end.max(end);
        blocks.push(Block {
            event,
            start_minute: start,
            end_minute: end,
            lane,
            lanes: 1,
        });
    }
    close_cluster(&mut blocks[cluster_start..], lane_ends.len());
    blocks
}

fn close_cluster(blocks: &mut [Block], lanes: usize) {
    for block in blocks {
        block.lanes = lanes.max(1);
    }
}

/// One all-day event drawn as a single bar across neighbouring days, as Outlook does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bar {
    pub event: usize,
    /// First and last column the bar covers.
    pub first: usize,
    pub last: usize,
    /// The line the bar sits on; bars on one line never overlap.
    pub lane: usize,
}

/// The all-day bars of one row of days. Bars that start earlier, and among those the longer
/// ones, take the top lines.
pub fn all_day_bars(days: &[Day]) -> Vec<Bar> {
    let mut bars = Vec::new();
    for (column, day) in days.iter().enumerate() {
        for &event in &day.all_day {
            if column > 0 && days[column - 1].all_day.contains(&event) {
                continue;
            }
            let last = (column..days.len())
                .take_while(|&next| days[next].all_day.contains(&event))
                .last()
                .unwrap_or(column);
            bars.push(Bar {
                event,
                first: column,
                last,
                lane: 0,
            });
        }
    }
    bars.sort_by_key(|bar| (bar.first, std::cmp::Reverse(bar.last), bar.event));
    let mut lanes: Vec<Vec<(usize, usize)>> = Vec::new();
    for bar in &mut bars {
        let free = |taken: &Vec<(usize, usize)>| {
            taken
                .iter()
                .all(|&(first, last)| last < bar.first || first > bar.last)
        };
        let lane = match lanes.iter().position(free) {
            Some(lane) => lane,
            None => {
                lanes.push(Vec::new());
                lanes.len() - 1
            }
        };
        lanes[lane].push((bar.first, bar.last));
        bar.lane = lane;
    }
    bars
}

/// The style classes of Outlook's 25 category colors (`preset0` Red .. `preset24`
/// DarkCranberry), painted in `style.css` as Rusty Teams' `CATEGORY_PRESETS`.
const CATEGORY_CLASSES: [&str; 25] = [
    "category-0",
    "category-1",
    "category-2",
    "category-3",
    "category-4",
    "category-5",
    "category-6",
    "category-7",
    "category-8",
    "category-9",
    "category-10",
    "category-11",
    "category-12",
    "category-13",
    "category-14",
    "category-15",
    "category-16",
    "category-17",
    "category-18",
    "category-19",
    "category-20",
    "category-21",
    "category-22",
    "category-23",
    "category-24",
];

/// The color class of the event's first category that has a color, as Outlook and Teams paint
/// it (Rusty Teams' `category_preset`); `presets` maps the mailbox's category names to their
/// color presets. `None` for no color or a preset Outlook does not define.
pub fn category_class(
    event: &CalendarEvent,
    presets: &HashMap<String, u8>,
) -> Option<&'static str> {
    let preset = event
        .categories
        .iter()
        .find_map(|name| presets.get(name).copied())?;
    CATEGORY_CLASSES.get(usize::from(preset)).copied()
}

/// Rusty Teams' `calendar.forward.*` texts.
pub fn forward_title() -> String {
    gettext("Forward meeting")
}

pub fn forward_series_title() -> String {
    gettext("Forward series")
}

pub fn forward_note() -> String {
    gettext("Add a note (optional)")
}

pub fn forward_no_people() -> String {
    gettext("Add at least one person.")
}

/// Rusty Teams' `can_forward`: an Outlook meeting someone else organizes, not cancelled.
pub fn can_forward(event: &CalendarEvent) -> bool {
    event.source == chatsvc::CalendarSource::Outlook
        && event.response != ResponseType::Organizer
        && !event.cancelled
}

/// The Forward buttons of a meeting's details, each with whether it forwards the series:
/// Forward, or for an occurrence of a series Forward Occurrence and Forward Series, as Rusty
/// Teams' details.
pub fn forward_choices(event: &CalendarEvent) -> Vec<(String, bool)> {
    if !can_forward(event) {
        Vec::new()
    } else if event.series_master_id.is_some() {
        vec![
            (gettext("Forward Occurrence"), false),
            (gettext("Forward Series"), true),
        ]
    } else {
        vec![(gettext("Forward"), false)]
    }
}

/// The calendar id that finds the event when Graph does not know its own id. None for one of a
/// series: the series can share it, and what is meant for one meeting would reach all of them.
pub fn own_uid(event: &CalendarEvent) -> Option<String> {
    let alone = !event.series && event.series_master_id.is_none();
    event.ical_uid.clone().filter(|_| alone)
}

/// Rusty Teams' `forward_target`: the event id to forward, and the iCal UID that finds a single
/// meeting when Outlook does not know its id. A series goes by its master.
pub fn forward_target(event: &CalendarEvent, series: bool) -> (String, Option<String>) {
    match event.series_master_id.as_ref().filter(|_| series) {
        Some(master) => (master.clone(), None),
        None => (event.object_id.clone(), own_uid(event)),
    }
}

pub fn subject(event: &CalendarEvent) -> String {
    let subject = if event.subject.trim().is_empty() {
        no_title()
    } else {
        event.subject.trim().to_owned()
    };
    if event.cancelled {
        // Translators: {subject} is the cancelled meeting's subject.
        canceled_subject(&gettext("Canceled: {subject}"), subject)
    } else {
        subject
    }
}

/// A cancelled meeting's subject in `template` ("Canceled: {subject}" translated), unless the
/// subject already says so: Outlook's prefix, or the template's own words around it.
fn canceled_subject(template: &str, subject: String) -> String {
    let (before, after) = template.split_once("{subject}").unwrap_or((template, ""));
    let marked = (!before.is_empty() || !after.is_empty())
        && subject.starts_with(before)
        && subject.ends_with(after)
        && subject.len() >= before.len() + after.len();
    if marked || has_canceled_prefix(&subject) {
        subject
    } else {
        crate::i18n::fill(template, &[("subject", &subject)])
    }
}

/// Outlook's "Canceled:", in any of its languages and any case. French has a space before the
/// colon, of whatever kind.
fn has_canceled_prefix(subject: &str) -> bool {
    subject
        .split_once(':')
        .is_some_and(|(word, _)| CANCELED_PREFIXES.contains(&word.trim().to_lowercase().as_str()))
}

/// "10:00 – 10:30", or "All day".
pub fn time_label<Tz: TimeZone>(event: &CalendarEvent, zone: &Tz, clock: Clock) -> String {
    if is_all_day(event, zone) {
        return all_day();
    }
    let start = event.start.with_timezone(zone);
    let end = event.end.with_timezone(zone);
    let ends_at_next_midnight =
        end.time() == NaiveTime::MIN && end.date_naive() == start.date_naive() + Duration::days(1);
    if start.date_naive() == end.date_naive() || ends_at_next_midnight {
        format!("{} – {}", clock.time(start.time()), clock.time(end.time()))
    } else {
        format!(
            "{} {} – {} {}",
            format::day_short(start.date_naive()),
            clock.time(start.time()),
            format::day_short(end.date_naive()),
            clock.time(end.time())
        )
    }
}

/// The When line of the details: "Tuesday, 15 December 2026 · 10:00 – 10:30".
pub fn when_label<Tz: TimeZone>(event: &CalendarEvent, zone: &Tz, clock: Clock) -> String {
    if is_all_day(event, zone) {
        let (first, end) = all_day_dates(event, zone);
        let last = end - Duration::days(1);
        return if first == last {
            tr!("{date} · All day", date = format::day_long_with_year(first))
        } else {
            tr!("{date} · All day", date = range_label(first, last))
        };
    }
    let start = event.start.with_timezone(zone);
    format!(
        "{} · {}",
        format::day_long_with_year(start.date_naive()),
        time_label(event, zone, clock)
    )
}

/// Under the subject in the agenda: who organizes it, or that you do.
pub fn detail(event: &CalendarEvent) -> String {
    if event.response == ResponseType::Organizer {
        return response_label(event.response);
    }
    event.organizer_name.clone().unwrap_or_default()
}

pub fn response_label(response: ResponseType) -> String {
    match response {
        ResponseType::Organizer => gettext("Organizer"),
        ResponseType::Accepted => gettext("Accepted"),
        ResponseType::Tentative => pgettext("answer to an invitation", "Tentative"),
        ResponseType::Declined => gettext("Declined"),
        ResponseType::NotResponded => gettext("Didn't respond"),
    }
}

/// How often a new meeting repeats, as the form offers it. The rest of the series (which day of the
/// week or month) follows from its first day.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepeatChoice {
    Never,
    Weekdays,
    Daily,
    Weekly,
    Monthly,
    Yearly,
}

impl RepeatChoice {
    pub const ALL: [RepeatChoice; 6] = [
        RepeatChoice::Never,
        RepeatChoice::Weekdays,
        RepeatChoice::Daily,
        RepeatChoice::Weekly,
        RepeatChoice::Monthly,
        RepeatChoice::Yearly,
    ];

    pub fn label(self) -> String {
        match self {
            RepeatChoice::Never => gettext("Does not repeat"),
            RepeatChoice::Weekdays => gettext("Weekdays"),
            RepeatChoice::Daily => gettext("Daily"),
            RepeatChoice::Weekly => gettext("Weekly"),
            RepeatChoice::Monthly => gettext("Monthly"),
            RepeatChoice::Yearly => gettext("Yearly"),
        }
    }

    /// The last day Teams proposes for a series: three months of days, six of weeks, twelve of
    /// months. Years go on without an end.
    pub fn until(self, first: NaiveDate) -> Option<NaiveDate> {
        let months = match self {
            RepeatChoice::Never | RepeatChoice::Yearly => return None,
            RepeatChoice::Daily => 3,
            RepeatChoice::Weekdays | RepeatChoice::Weekly => 6,
            RepeatChoice::Monthly => 12,
        };
        first.checked_add_months(chrono::Months::new(months))
    }

    /// The series whose first meeting is on `first`.
    pub fn starting(self, first: NaiveDate) -> Repeat {
        const WORK_WEEK: [Weekday; 5] = [
            Weekday::Mon,
            Weekday::Tue,
            Weekday::Wed,
            Weekday::Thu,
            Weekday::Fri,
        ];
        match self {
            RepeatChoice::Never => Repeat::Never,
            RepeatChoice::Weekdays => Repeat::weekly_on(WORK_WEEK),
            RepeatChoice::Daily => Repeat::Daily { every: 1 },
            RepeatChoice::Weekly => Repeat::weekly_on([first.weekday()]),
            RepeatChoice::Monthly => Repeat::Monthly {
                every: 1,
                on: MonthDay::Date,
            },
            RepeatChoice::Yearly => Repeat::Yearly { on: MonthDay::Date },
        }
    }
}

pub fn show_as_label(show_as: ShowAs) -> String {
    match show_as {
        ShowAs::Free => gettext("Free"),
        ShowAs::WorkingElsewhere => gettext("Working elsewhere"),
        ShowAs::Tentative => pgettext("calendar availability", "Tentative"),
        ShowAs::Busy => pgettext("calendar availability", "Busy"),
        ShowAs::OutOfOffice => gettext("Out of office"),
    }
}

/// Accept, Tentative and Decline are offered on invitations from someone else.
pub fn can_respond(event: &CalendarEvent) -> bool {
    event.response != ResponseType::Organizer && event.organizer_name.is_some() && !event.cancelled
}

/// Rusty Teams' `can_propose_time`: someone else's meeting that is not over, whose organizer takes
/// proposals (known once the details are read). The form has one date, so whole days and meetings
/// over midnight are left out, and the hour that comes twice when the clocks go back.
pub fn can_propose_time<Tz: TimeZone>(
    event: &CalendarEvent,
    zone: &Tz,
    now: DateTime<Utc>,
) -> bool {
    let local = |at: DateTime<Utc>| at.with_timezone(zone).naive_local();
    let (start, end) = (local(event.start), local(event.end));
    let as_shown = moments(start.date(), start.time(), end.time(), zone);
    can_forward(event)
        && can_respond(event)
        && event.allow_time_proposals == Some(true)
        && !event.all_day
        && event.end > now
        && start.date() == end.date()
        && as_shown == Ok((event.start, event.end))
}

/// The Teams link of an online meeting.
pub fn join_url(event: &CalendarEvent) -> Option<&str> {
    event
        .join_url
        .as_deref()
        .filter(|_| event.online && !event.cancelled)
}

/// Join is offered from five minutes before the start until the end.
pub fn join_available(event: &CalendarEvent, now: DateTime<Utc>) -> bool {
    join_url(event).is_some()
        && now >= event.start - Duration::minutes(JOIN_LEAD_MINUTES)
        && now < event.end
}

/// "Today", "Tomorrow", else "Thursday, 17 December".
pub fn day_heading(day: NaiveDate, today: NaiveDate) -> String {
    if day == today {
        gettext("Today")
    } else if today.succ_opt() == Some(day) {
        gettext("Tomorrow")
    } else {
        format::capitalized(&format::day_long(day))
    }
}

/// The agenda: what is left of today and the next six days, by day. Events are indexes.
pub fn agenda<Tz: TimeZone>(
    events: &[CalendarEvent],
    now: DateTime<Utc>,
    zone: &Tz,
) -> Vec<(NaiveDate, Vec<usize>)> {
    let today = local_date(now, zone);
    let last_day = today + Duration::days(AGENDA_DAYS - 1);
    let mut placed: Vec<(NaiveDate, usize)> = events
        .iter()
        .enumerate()
        .filter(|(_, event)| {
            let ahead = if is_all_day(event, zone) {
                all_day_dates(event, zone).1 > today
            } else {
                event.end > now
            };
            !event.cancelled && shown(event) && ahead
        })
        .map(|(index, event)| {
            let start = if is_all_day(event, zone) {
                all_day_dates(event, zone).0
            } else {
                local_date(event.start, zone)
            };
            (start.max(today), index)
        })
        .filter(|(day, _)| *day <= last_day)
        .collect();
    placed.sort_by_key(|&(day, index)| {
        let event = &events[index];
        (day, !is_all_day(event, zone), event.start, event.end)
    });
    let mut days: Vec<(NaiveDate, Vec<usize>)> = Vec::new();
    for (date, index) in placed {
        match days.last_mut() {
            Some((last, indexes)) if *last == date => indexes.push(index),
            _ => days.push((date, vec![index])),
        }
    }
    days
}

/// Someone to invite: a person from your chats (their email looked up when sending), or an
/// address typed in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invitee {
    pub user_id: Option<String>,
    pub name: String,
    pub mail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeetingDraft {
    pub subject: String,
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    pub local_start: NaiveDateTime,
    pub local_end: NaiveDateTime,
    pub repeat: Repeat,
    /// The last day of the series; `None` goes on without an end.
    pub repeat_until: Option<NaiveDate>,
    pub details: String,
    pub show_as: ShowAs,
    pub people: Vec<Invitee>,
}

/// A new meeting starts at the next half hour and lasts 30 minutes, as in Teams.
pub fn default_window<Tz: TimeZone>(
    now: DateTime<Utc>,
    zone: &Tz,
) -> (NaiveDateTime, NaiveDateTime) {
    let local = now.with_timezone(zone).naive_local();
    let past = i64::from(local.minute()) % TIME_STEP_MINUTES;
    let start = local
        .with_second(0)
        .and_then(|time| time.with_nanosecond(0))
        .unwrap_or(local)
        - Duration::minutes(past)
        + Duration::minutes(TIME_STEP_MINUTES);
    (start, start + Duration::minutes(DEFAULT_LENGTH_MINUTES))
}

fn utc_of<Tz: TimeZone>(zone: &Tz, local: NaiveDateTime) -> Option<DateTime<Utc>> {
    zone.from_local_datetime(&local)
        .earliest()
        .map(|moment| moment.with_timezone(&Utc))
}

/// What the New meeting form holds.
#[derive(Debug, Clone)]
pub struct FormValues {
    pub subject: String,
    pub date: NaiveDate,
    pub start: NaiveTime,
    pub end: NaiveTime,
    pub repeat: Repeat,
    /// The last day of the series; `None` goes on without an end.
    pub repeat_until: Option<NaiveDate>,
    pub details: String,
    pub show_as: ShowAs,
    pub people: Vec<Invitee>,
}

/// The End list counts from the start, so an end at or before it is on the next day.
fn end_day(date: NaiveDate, start: NaiveTime, end: NaiveTime) -> NaiveDate {
    if end <= start {
        date + Duration::days(1)
    } else {
        date
    }
}

/// The moments of what the date and time lists say.
pub fn moments<Tz: TimeZone>(
    date: NaiveDate,
    start: NaiveTime,
    end: NaiveTime,
    zone: &Tz,
) -> Result<(DateTime<Utc>, DateTime<Utc>), String> {
    let last = end_day(date, start, end);
    let start = utc_of(zone, date.and_time(start))
        .ok_or_else(|| gettext("That start time does not exist."))?;
    let end =
        utc_of(zone, last.and_time(end)).ok_or_else(|| gettext("That end time does not exist."))?;
    if end <= start {
        return Err(gettext("The end must be after the start."));
    }
    Ok((start, end))
}

/// Checks the form as Rusty Teams does. The End list counts from the start, so an end at or
/// before the start is on the next day ("23:00 – 01:00 (2 h)").
pub fn draft_from_form<Tz: TimeZone>(
    values: FormValues,
    zone: &Tz,
) -> Result<MeetingDraft, String> {
    let subject = values.subject.trim();
    if subject.is_empty() {
        return Err(gettext("Add a title."));
    }
    if values.repeat_until.is_some_and(|until| until < values.date) {
        return Err(gettext("The series cannot end before its first meeting."));
    }
    let (start, end) = moments(values.date, values.start, values.end, zone)?;
    let local_start = values.date.and_time(values.start);
    let local_end = end_day(values.date, values.start, values.end).and_time(values.end);
    Ok(MeetingDraft {
        subject: subject.to_owned(),
        start,
        end,
        local_start,
        local_end,
        repeat: values.repeat,
        repeat_until: values.repeat_until,
        details: values.details.trim().to_owned(),
        show_as: values.show_as,
        people: values.people,
    })
}

/// Whether you can change a meeting: one you organize that is not called off. One that also sits
/// in a Google or CalDAV calendar stays as it is, only the Outlook copy would change (Rusty Teams'
/// `can_edit`).
pub fn can_edit(event: &CalendarEvent) -> bool {
    event.source == CalendarSource::Outlook
        && !event
            .sources
            .iter()
            .any(|source| matches!(source, CalendarSource::Google | CalendarSource::CalDav))
        && event.response == ResponseType::Organizer
        && !event.cancelled
}

/// A meeting of yours open in the form, as Rusty Teams' `meeting_edit.rs`. Of a series only this
/// one changes.
#[derive(Debug, Clone)]
pub struct MeetingEdit {
    pub event: CalendarEvent,
    /// Your own text, without the join information: that stays in the invitation.
    pub details: String,
    /// Everyone invited with an address. The others, and the rooms, stay as they are.
    pub people: Vec<Invitee>,
}

impl MeetingEdit {
    /// `event` with its details, read for this edit.
    pub fn new(event: CalendarEvent) -> Self {
        let details = event.body_html.as_deref().map(chatsvc::split_event_body);
        let people = event
            .attendees
            .iter()
            .filter(|attendee| attendee.address.is_some() && !event.is_organizer(attendee))
            .map(|attendee| Invitee {
                user_id: None,
                name: attendee.name.clone(),
                mail: attendee.address.clone(),
            })
            .collect();
        Self {
            details: details.map(|(own, _)| own).unwrap_or_default(),
            people,
            event,
        }
    }

    /// Someone else gets the change.
    pub fn has_guests(&self) -> bool {
        let mut attendees = self.event.attendees.iter();
        attendees.any(|attendee| !self.event.is_organizer(attendee))
    }

    pub fn is_optional(&self, address: &str) -> bool {
        self.event.attendees.iter().any(|attendee| {
            !attendee.required
                && attendee
                    .address
                    .as_deref()
                    .is_some_and(|known| known.eq_ignore_ascii_case(address))
        })
    }

    /// The form has one day, a time on it and an end within a day after that. Other events keep
    /// their times: whole days, longer ones, and those that end when they start.
    pub fn has_times<Tz: TimeZone>(&self, zone: &Tz) -> bool {
        let local = |at: DateTime<Utc>| at.with_timezone(zone).naive_local();
        let length = local(self.event.end) - local(self.event.start);
        !self.event.all_day && length > Duration::zero() && length <= Duration::days(1)
    }

    /// The meeting as it was, to send only what changes. Without the form's checks: one without
    /// a title is there too.
    pub fn original<Tz: TimeZone>(&self, zone: &Tz) -> MeetingDraft {
        let local = |at: DateTime<Utc>| at.with_timezone(zone).naive_local();
        MeetingDraft {
            subject: self.event.subject.clone(),
            start: self.event.start,
            end: self.event.end,
            local_start: local(self.event.start),
            local_end: local(self.event.end),
            repeat: Repeat::Never,
            repeat_until: None,
            details: self.details.clone(),
            show_as: self.event.show_as,
            people: self.people.clone(),
        }
    }

    /// The meeting as the form has it now.
    pub fn edited<Tz: TimeZone>(
        &self,
        mut values: FormValues,
        zone: &Tz,
    ) -> Result<MeetingDraft, String> {
        let original = self.original(zone);
        values.repeat = Repeat::Never;
        values.repeat_until = None;
        // Spaces around the title are no change of it.
        let kept_title = values.subject.trim() == original.subject.trim();
        let subject = |draft: &MeetingDraft| match kept_title {
            true => original.subject.clone(),
            false => draft.subject.clone(),
        };
        let untouched = values.date == original.local_start.date()
            && values.start == original.local_start.time()
            && values.end == original.local_end.time();
        if untouched || !self.has_times(zone) {
            // The check of the title, with times that pass.
            let noon = NaiveTime::from_hms_opt(12, 0, 0).unwrap_or_default();
            (values.start, values.end) = (noon, noon + Duration::hours(1));
            let draft = draft_from_form(values, zone)?;
            return Ok(MeetingDraft {
                subject: subject(&draft),
                start: original.start,
                end: original.end,
                local_start: original.local_start,
                local_end: original.local_end,
                ..draft
            });
        }
        let mut draft = draft_from_form(values, zone)?;
        draft.subject = subject(&draft);
        // Times you did not touch stay to the moment: in the hour that comes twice when the
        // clocks go back, the form means the first.
        if draft.local_start == original.local_start {
            draft.start = original.start;
        }
        if draft.local_end == original.local_end {
            draft.end = original.end;
        }
        if draft.end <= draft.start {
            return Err(gettext("The end must be after the start."));
        }
        Ok(draft)
    }
}

/// The times of the New meeting lists: every half hour of the day.
pub fn time_choices() -> Vec<NaiveTime> {
    (0..MINUTES_PER_DAY / TIME_STEP_MINUTES)
        .filter_map(|step| {
            let minutes = step * TIME_STEP_MINUTES;
            NaiveTime::from_hms_opt((minutes / 60) as u32, (minutes % 60) as u32, 0)
        })
        .collect()
}

/// The ends of the End list, counted from the start: every half hour for a day, and the length a
/// meeting has when that is none of them.
pub fn end_choices(start: NaiveTime, end: NaiveTime) -> Vec<NaiveTime> {
    let length = match end - start {
        length if length <= Duration::zero() => length + Duration::days(1),
        length => length,
    };
    let mut lengths: Vec<Duration> = (1..=MINUTES_PER_DAY / TIME_STEP_MINUTES)
        .map(|step| Duration::minutes(step * TIME_STEP_MINUTES))
        .collect();
    if let Err(place) = lengths.binary_search(&length) {
        lengths.insert(place, length);
    }
    lengths.into_iter().map(|length| start + length).collect()
}

/// "10:30 (30 min)", "11:00 (1 h)", "11:30 (1.5 h)": the End list says how long it gets.
pub fn end_choice_label(start: NaiveTime, end: NaiveTime, clock: Clock) -> String {
    let mut minutes = (end - start).num_minutes();
    if minutes <= 0 {
        minutes += MINUTES_PER_DAY;
    }
    let length = if minutes < 60 {
        tr!("{minutes} min", minutes = minutes)
    } else if minutes % 60 == 0 {
        tr!("{hours} h", hours = minutes / 60)
    } else {
        tr!("{hours} h", hours = format::decimal(minutes as f64 / 60.0))
    };
    format!("{} ({length})", clock.time(end))
}

/// Which reminder a meeting is due for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Phase {
    Soon,
    Started,
}

/// Online meetings you have not declined remind 5 minutes ahead and again at the start (for
/// up to 5 minutes, never past the end), as Rusty Teams' meeting toasts do.
pub fn phase_at(event: &CalendarEvent, now: DateTime<Utc>) -> Option<Phase> {
    if event.all_day || join_url(event).is_none() || !shown(event) {
        return None;
    }
    let opens = event.start - Duration::minutes(REMINDER_LEAD_MINUTES);
    let started_until = event
        .end
        .min(event.start + Duration::minutes(REMINDER_GRACE_MINUTES));
    if now >= opens && now < event.start {
        Some(Phase::Soon)
    } else {
        (now >= event.start && now < started_until).then_some(Phase::Started)
    }
}

/// "10:00 - starts in 4 min", "10:00 - started".
pub fn reminder_text<Tz: TimeZone>(
    event: &CalendarEvent,
    phase: Phase,
    now: DateTime<Utc>,
    zone: &Tz,
    clock: Clock,
) -> String {
    let clock = clock.time(event.start.with_timezone(zone).time());
    match phase {
        Phase::Started => tr!("{clock} - started", clock = clock),
        Phase::Soon => match ((event.start - now).num_seconds().max(0) + 59) / 60 {
            0 => tr!("{clock} - starting now", clock = clock),
            minutes => trn!(
                "{clock} - starts in {minutes} min",
                "{clock} - starts in {minutes} min",
                minutes,
                clock = clock,
                minutes = minutes,
            ),
        },
    }
}

/// Which reminders were shown, so each phase of a meeting shows once.
#[derive(Debug, Default)]
pub struct Reminders {
    shown: HashSet<(String, Phase)>,
}

pub fn reminder_key(event: &CalendarEvent) -> String {
    format!("{}@{}", event.object_id, event.start.timestamp())
}

impl Reminders {
    /// The meetings (indexes) whose reminder is due now. Meetings that left the calendar are
    /// forgotten.
    pub fn due(&mut self, events: &[CalendarEvent], now: DateTime<Utc>) -> Vec<(usize, Phase)> {
        let keys: HashSet<String> = events.iter().map(reminder_key).collect();
        self.shown.retain(|(key, _)| keys.contains(key));
        let mut due = Vec::new();
        for (index, event) in events.iter().enumerate() {
            let Some(phase) = phase_at(event, now) else {
                continue;
            };
            if self.shown.insert((reminder_key(event), phase)) {
                due.push((index, phase));
            }
        }
        due
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cancelled_subject_is_known_in_every_language() {
        for subject in [
            "Canceled: Sync",
            "Cancelled: Sync",
            "Annullato: Sync",
            "Annulé: Sync",
            "Annulé : Sync",
            "Annulé\u{a0}: Sync",
            "Annulé\u{202f}: Sync",
            "ANNULÉ : Sync",
            "Cancelado: Sync",
            "cancelada: Sync",
            "Abgesagt: Sync",
            "Abgesagt:Sync",
        ] {
            for template in ["Canceled: {subject}", "Annulé\u{a0}: {subject}"] {
                assert_eq!(canceled_subject(template, subject.into()), subject);
            }
        }
        for subject in [
            "Canceled",
            "Canceled flights: what now",
            "Sync: canceled: no",
            "Re: Sync",
            ": Sync",
        ] {
            assert_eq!(
                canceled_subject("Canceled: {subject}", subject.into()),
                format!("Canceled: {subject}")
            );
        }
    }

    #[test]
    fn a_cancelled_subject_is_marked_once() {
        let english = "Canceled: {subject}";
        assert_eq!(canceled_subject(english, "Sync".into()), "Canceled: Sync");
        assert_eq!(
            canceled_subject(english, "Canceled: Sync".into()),
            "Canceled: Sync"
        );
        let prefix = "Annullato: {subject}";
        assert_eq!(canceled_subject(prefix, "Sync".into()), "Annullato: Sync");
        assert_eq!(
            canceled_subject(prefix, "Annullato: Sync".into()),
            "Annullato: Sync"
        );
        assert_eq!(
            canceled_subject(prefix, "Canceled: Sync".into()),
            "Canceled: Sync"
        );
        let suffix = "{subject} (annullato)";
        assert_eq!(canceled_subject(suffix, "Sync".into()), "Sync (annullato)");
        assert_eq!(
            canceled_subject(suffix, "Sync (annullato)".into()),
            "Sync (annullato)"
        );
    }

    #[test]
    fn a_series_takes_its_day_from_its_first_meeting() {
        // 14 October 2026 is a Wednesday.
        let first = date(2026, 10, 14);
        assert_eq!(RepeatChoice::Never.starting(first), Repeat::Never);
        let months = |months| first.checked_add_months(chrono::Months::new(months));
        assert_eq!(RepeatChoice::Daily.until(first), months(3));
        assert_eq!(RepeatChoice::Weekdays.until(first), months(6));
        assert_eq!(RepeatChoice::Monthly.until(first), months(12));
        assert_eq!(RepeatChoice::Yearly.until(first), None);
        assert_eq!(
            RepeatChoice::Weekly.starting(first),
            Repeat::weekly_on([Weekday::Wed])
        );
        let Repeat::Weekly { days, every, .. } = RepeatChoice::Weekdays.starting(first) else {
            panic!("weekdays are a weekly series");
        };
        assert_eq!((days.len(), every), (5, 1));
        assert!(!days.contains(Weekday::Sat) && !days.contains(Weekday::Sun));
        assert_eq!(
            RepeatChoice::Monthly.starting(first),
            Repeat::Monthly {
                every: 1,
                on: MonthDay::Date
            }
        );
    }
    use chrono::FixedOffset;

    fn date(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    fn at(y: i32, m: u32, d: u32, h: u32, min: u32) -> DateTime<Utc> {
        date(y, m, d).and_hms_opt(h, min, 0).unwrap().and_utc()
    }

    fn event(id: &str, start: DateTime<Utc>, minutes: i64) -> CalendarEvent {
        CalendarEvent {
            object_id: id.to_owned(),
            subject: format!("Meeting {id}"),
            start,
            end: start + Duration::minutes(minutes),
            online: true,
            join_url: Some(format!("https://teams.microsoft.com/l/meetup-join/{id}")),
            organizer_name: Some("Mei Lin".to_owned()),
            response: ResponseType::Accepted,
            ..Default::default()
        }
    }

    #[test]
    fn views_start_on_monday_and_work_week_skips_to_the_next_one_on_weekends() {
        let wednesday = date(2026, 12, 16);
        assert_eq!(Span::Week.start_for(wednesday), date(2026, 12, 14));
        assert_eq!(Span::WorkWeek.start_for(wednesday), date(2026, 12, 14));
        assert_eq!(
            Span::WorkWeek.start_for(date(2026, 12, 19)),
            date(2026, 12, 21)
        );
        assert_eq!(Span::WorkWeek.dates(date(2026, 12, 14)).len(), 5);
        assert_eq!(Span::Day.start_for(wednesday), wednesday);
        // December 2026 starts on a Tuesday: the grid starts the Monday before.
        assert_eq!(Span::Month.start_for(wednesday), date(2026, 11, 30));
        assert_eq!(Span::Month.dates(date(2026, 11, 30)).len(), 42);
    }

    #[test]
    fn moving_goes_by_day_week_or_month() {
        assert_eq!(Span::Day.shifted(date(2026, 12, 31), 1), date(2027, 1, 1));
        assert_eq!(
            Span::Week.shifted(date(2026, 12, 14), -1),
            date(2026, 12, 7)
        );
        let december = Span::Month.start_for(date(2026, 12, 1));
        let january = Span::Month.shifted(december, 1);
        assert_eq!(month_shown(january), date(2027, 1, 1));
        assert_eq!(Span::Month.shifted(january, -1), december);
    }

    #[test]
    fn titles_name_the_range() {
        assert_eq!(
            Span::WorkWeek.title(date(2026, 12, 14)),
            "14–18 December 2026"
        );
        assert_eq!(
            Span::Week.title(date(2026, 11, 30)),
            "30 November – 6 December 2026"
        );
        assert_eq!(
            Span::Week.title(date(2026, 12, 28)),
            "28 December 2026 – 3 January 2027"
        );
        assert_eq!(
            Span::Day.title(date(2026, 12, 15)),
            "Tuesday, 15 December 2026"
        );
        assert_eq!(Span::Month.title(date(2026, 11, 30)), "December 2026");
    }

    #[test]
    fn overlapping_meetings_share_the_column() {
        let day = date(2026, 12, 15);
        let events = vec![
            event("a", at(2026, 12, 15, 9, 0), 60),
            event("b", at(2026, 12, 15, 9, 30), 60),
            event("c", at(2026, 12, 15, 11, 0), 30),
        ];
        let laid = days(&events, &[day], &Utc);
        let blocks = &laid[0].blocks;
        assert_eq!(blocks.len(), 3);
        assert_eq!((blocks[0].lane, blocks[0].lanes), (0, 2));
        assert_eq!((blocks[1].lane, blocks[1].lanes), (1, 2));
        assert_eq!((blocks[2].lane, blocks[2].lanes), (0, 1));
        assert_eq!((blocks[2].start_minute, blocks[2].end_minute), (660, 690));
    }

    #[test]
    fn a_meeting_past_midnight_is_cut_per_day_and_declined_ones_leave() {
        let late = event("late", at(2026, 12, 15, 23, 0), 120);
        let mut declined = event("no", at(2026, 12, 15, 10, 0), 30);
        declined.response = ResponseType::Declined;
        let laid = days(
            &[late, declined],
            &[date(2026, 12, 15), date(2026, 12, 16)],
            &Utc,
        );
        assert_eq!(laid[0].blocks.len(), 1);
        assert_eq!(laid[0].blocks[0].end_minute, MINUTES_PER_DAY);
        assert_eq!(laid[1].blocks[0].start_minute, 0);
        assert_eq!(laid[1].blocks[0].end_minute, 60);
    }

    #[test]
    fn all_day_events_land_on_their_days_whatever_zone_they_come_in() {
        let rome = FixedOffset::east_opt(3600).unwrap();
        let dates = [date(2026, 12, 15), date(2026, 12, 16), date(2026, 12, 17)];
        // Sent as UTC midnight (one day).
        let utc = CalendarEvent {
            all_day: true,
            start: at(2026, 12, 16, 0, 0),
            end: at(2026, 12, 17, 0, 0),
            ..Default::default()
        };
        // Sent as Rome midnight (two days).
        let local = CalendarEvent {
            all_day: true,
            start: midnight(date(2026, 12, 15), &rome),
            end: midnight(date(2026, 12, 17), &rome),
            ..Default::default()
        };
        let laid = days(&[utc, local], &dates, &rome);
        assert_eq!(laid[0].all_day, vec![1]);
        assert_eq!(laid[1].all_day, vec![0, 1]);
        assert!(laid[2].all_day.is_empty());
        assert!(laid.iter().all(|day| day.blocks.is_empty()));
        let bars = all_day_bars(&laid);
        assert_eq!(bars.len(), 2);
        assert_eq!(
            (bars[0].event, bars[0].first, bars[0].last, bars[0].lane),
            (1, 0, 1, 0)
        );
        assert_eq!(
            (bars[1].event, bars[1].first, bars[1].last, bars[1].lane),
            (0, 1, 1, 1)
        );
    }

    /// Rusty Teams #755: a one-day all-day event sent as UTC midnight covers one day in any
    /// time zone, and a three-day one each of its days once.
    #[test]
    fn an_all_day_event_covers_its_own_days_in_any_time_zone() {
        let dates: Vec<_> = (14..=18).map(|day| date(2026, 12, day)).collect();
        let holiday = CalendarEvent {
            all_day: true,
            start: at(2026, 12, 15, 0, 0),
            end: at(2026, 12, 16, 0, 0),
            ..Default::default()
        };
        let trip = CalendarEvent {
            end: at(2026, 12, 18, 0, 0),
            ..holiday.clone()
        };
        for hours in [-10, -5, 0, 1, 9, 14] {
            let zone = FixedOffset::east_opt(hours * 3600).unwrap();
            let laid = days(&[holiday.clone(), trip.clone()], &dates, &zone);
            let covered: Vec<_> = laid.iter().map(|day| day.all_day.clone()).collect();
            assert_eq!(
                covered,
                [vec![], vec![0, 1], vec![1], vec![1], vec![]],
                "UTC{hours:+}"
            );
        }
    }

    /// Sent as midnight in the mailbox's zone while this computer is elsewhere (travelling):
    /// the nearest UTC midnight names the day, as Rusty Teams #755. A local midnight still
    /// counts first, for zones more than 12 hours from UTC.
    #[test]
    fn an_all_day_event_from_another_zone_keeps_its_day() {
        let rome = FixedOffset::east_opt(3600).unwrap();
        let new_york = FixedOffset::west_opt(5 * 3600).unwrap();
        let tokyo = FixedOffset::east_opt(9 * 3600).unwrap();
        let in_rome = CalendarEvent {
            all_day: true,
            start: midnight(date(2026, 12, 15), &rome),
            end: midnight(date(2026, 12, 16), &rome),
            ..Default::default()
        };
        let one_day = (date(2026, 12, 15), date(2026, 12, 16));
        for zone in [rome, new_york, tokyo] {
            assert_eq!(all_day_dates(&in_rome, &zone), one_day, "{zone}");
        }
        let kiribati = FixedOffset::east_opt(14 * 3600).unwrap();
        let in_kiribati = CalendarEvent {
            all_day: true,
            start: midnight(date(2026, 12, 15), &kiribati),
            end: midnight(date(2026, 12, 16), &kiribati),
            ..Default::default()
        };
        assert_eq!(all_day_dates(&in_kiribati, &kiribati), one_day);
    }

    #[test]
    fn labels_say_when() {
        let meeting = event("a", at(2026, 12, 15, 9, 0), 30);
        assert_eq!(time_label(&meeting, &Utc, Clock::Hours24), "09:00 – 09:30");
        let at_noon = event("n", at(2026, 12, 15, 11, 45), 30);
        assert_eq!(
            time_label(&at_noon, &Utc, Clock::Hours12),
            "11:45\u{a0}AM – 12:15\u{a0}PM"
        );
        assert_eq!(
            when_label(&meeting, &Utc, Clock::Hours24),
            "Tuesday, 15 December 2026 · 09:00 – 09:30"
        );
        let mut cancelled = meeting.clone();
        cancelled.cancelled = true;
        assert_eq!(subject(&cancelled), "Canceled: Meeting a");
        cancelled.subject = "Canceled: Meeting a".to_owned();
        assert_eq!(subject(&cancelled), "Canceled: Meeting a");
        assert!(join_url(&cancelled).is_none());
        assert!(!can_respond(&cancelled));
        let mut untitled = meeting;
        untitled.subject = " ".to_owned();
        assert_eq!(subject(&untitled), no_title());
    }

    #[test]
    fn join_opens_five_minutes_before_the_start() {
        let meeting = event("a", at(2026, 12, 15, 9, 0), 30);
        assert!(!join_available(&meeting, at(2026, 12, 15, 8, 54)));
        assert!(join_available(&meeting, at(2026, 12, 15, 8, 55)));
        assert!(join_available(&meeting, at(2026, 12, 15, 9, 29)));
        assert!(!join_available(&meeting, at(2026, 12, 15, 9, 30)));
    }

    #[test]
    fn the_agenda_lists_the_coming_week_by_day() {
        let now = at(2026, 12, 15, 10, 0);
        let events = vec![
            event("past", at(2026, 12, 15, 8, 0), 30),
            event("today", at(2026, 12, 15, 14, 0), 30),
            event("tomorrow", at(2026, 12, 16, 9, 0), 30),
            event("far", at(2026, 12, 25, 9, 0), 30),
            CalendarEvent {
                object_id: "holiday".to_owned(),
                all_day: true,
                start: at(2026, 12, 16, 0, 0),
                end: at(2026, 12, 17, 0, 0),
                ..Default::default()
            },
        ];
        let days = agenda(&events, now, &Utc);
        assert_eq!(
            days,
            vec![
                (date(2026, 12, 15), vec![1]),
                (date(2026, 12, 16), vec![4, 2])
            ]
        );
        assert_eq!(
            day_heading(date(2026, 12, 16), date(2026, 12, 15)),
            "Tomorrow"
        );
        assert_eq!(
            day_heading(date(2026, 12, 17), date(2026, 12, 15)),
            "Thursday, 17 December"
        );
    }

    fn own(start: DateTime<Utc>, minutes: i64) -> MeetingEdit {
        MeetingEdit::new(CalendarEvent {
            subject: "Planning".into(),
            start,
            end: start + Duration::minutes(minutes),
            response: ResponseType::Organizer,
            ..Default::default()
        })
    }

    fn form_of(edit: &MeetingEdit, zone: &impl TimeZone) -> FormValues {
        let original = edit.original(zone);
        FormValues {
            subject: original.subject,
            date: original.local_start.date(),
            start: original.local_start.time(),
            end: original.local_end.time(),
            repeat: Repeat::Never,
            repeat_until: None,
            details: original.details,
            show_as: original.show_as,
            people: original.people,
        }
    }

    #[test]
    fn only_your_own_outlook_meetings_can_be_edited() {
        let mine = own(Utc::now(), 30).event;
        assert!(can_edit(&mine));
        let changed = |change: fn(&mut CalendarEvent)| {
            let mut event = mine.clone();
            change(&mut event);
            can_edit(&event)
        };
        assert!(!changed(|event| event.cancelled = true));
        assert!(!changed(|event| event.response = ResponseType::Accepted));
        assert!(!changed(|event| event.source = CalendarSource::Google));
        assert!(!changed(
            |event| event.sources = vec![CalendarSource::CalDav]
        ));
    }

    #[test]
    fn an_untouched_time_stays_to_the_moment() {
        // 02:15 comes twice that night in Rome; this meeting is in the second.
        let rome = chatsvc::ical::resolve_tzid("Europe/Rome").unwrap();
        let start = Utc.with_ymd_and_hms(2026, 10, 25, 1, 15, 20).unwrap();
        let edit = own(start, 40);
        let mut form = form_of(&edit, &rome);
        form.subject = "Plan".into();
        let draft = edit.edited(form, &rome).unwrap();
        assert_eq!((draft.start, draft.end), (edit.event.start, edit.event.end));
    }

    #[test]
    fn another_title_never_moves_a_meeting() {
        let rome = chatsvc::ical::resolve_tzid("Europe/Rome").unwrap();
        let at = |month, day, hour, minute| {
            Utc.with_ymd_and_hms(2027, month, day, hour, minute, 0)
                .unwrap()
        };
        for (start, minutes) in [
            // Ends when it starts.
            (at(6, 1, 8, 0), 0),
            // 02:45 to 02:15, the clocks go back in between.
            (at(10, 31, 0, 45), 30),
            // 24 hours that are 25 on the clock, and 23.
            (at(3, 27, 9, 0), 1440),
            (at(10, 30, 8, 0), 1440),
            // Over midnight.
            (at(6, 1, 21, 30), 60),
        ] {
            let edit = own(start, minutes);
            let mut form = form_of(&edit, &rome);
            form.subject = "Plan".into();
            let draft = edit.edited(form, &rome).unwrap();
            assert_eq!((draft.start, draft.end), (edit.event.start, edit.event.end));
        }
    }

    #[test]
    fn a_new_time_is_proposed_for_others_meetings_that_take_proposals() {
        let start = Utc.with_ymd_and_hms(2026, 12, 14, 9, 0, 0).unwrap();
        let mut invited = event("a", start, 60);
        invited.organizer_name = Some("Mei Lin".into());
        invited.response = ResponseType::NotResponded;
        let offered = |event: &CalendarEvent| can_propose_time(event, &Utc, start);
        // Not known before the details are read.
        assert!(!offered(&invited));
        invited.allow_time_proposals = Some(true);
        assert!(offered(&invited));
        assert!(!can_propose_time(&invited, &Utc, invited.end));
        let change = |change: fn(&mut CalendarEvent)| {
            let mut event = invited.clone();
            change(&mut event);
            event
        };
        assert!(!offered(&change(
            |event| event.allow_time_proposals = Some(false)
        )));
        assert!(!offered(&change(
            |event| event.response = ResponseType::Organizer
        )));
        assert!(!offered(&change(|event| event.cancelled = true)));
        assert!(!offered(&change(|event| event.all_day = true)));
        // 20:00 to 01:00: the form has one date.
        assert!(!offered(&change(|event| {
            event.start += Duration::hours(11);
            event.end = event.start + Duration::hours(5);
        })));
        // 02:45 to 02:15 as the clocks go back: the lists would read it as nearly a day.
        let rome = chatsvc::ical::resolve_tzid("Europe/Rome").unwrap();
        let night = change(|event| {
            event.start = Utc.with_ymd_and_hms(2027, 10, 31, 0, 45, 0).unwrap();
            event.end = event.start + Duration::minutes(30);
        });
        assert!(can_propose_time(&night, &Utc, start));
        assert!(!can_propose_time(&night, &rome, start));
    }

    #[test]
    fn an_end_at_or_before_the_start_is_on_the_next_day() {
        let day = NaiveDate::from_ymd_opt(2026, 12, 14).unwrap();
        let at = |hour| NaiveTime::from_hms_opt(hour, 0, 0).unwrap();
        let length = |start, end| {
            let (start, end) = moments(day, at(start), at(end), &Utc).unwrap();
            (end - start).num_hours()
        };
        assert_eq!((length(9, 10), length(23, 1), length(9, 9)), (1, 2, 24));
    }

    #[test]
    fn spaces_around_a_title_are_no_change() {
        let mut edit = own(Utc.with_ymd_and_hms(2026, 12, 14, 9, 0, 0).unwrap(), 30);
        edit.event.subject = " Planning ".into();
        let draft = edit.edited(form_of(&edit, &Utc), &Utc).unwrap();
        assert_eq!(draft.subject, " Planning ");
    }

    #[test]
    fn whole_days_keep_their_days() {
        let mut edit = own(
            Utc.with_ymd_and_hms(2026, 12, 14, 0, 0, 0).unwrap(),
            2 * 1440,
        );
        assert!(!edit.has_times(&Utc));
        edit.event.all_day = true;
        let mut form = form_of(&edit, &Utc);
        form.subject = "Fair".into();
        let draft = edit.edited(form.clone(), &Utc).unwrap();
        assert_eq!((draft.start, draft.end), (edit.event.start, edit.event.end));
        assert_eq!(draft.subject, "Fair");
        form.subject = " ".into();
        assert!(edit.edited(form, &Utc).is_err());
    }

    #[test]
    fn the_end_list_has_the_length_a_meeting_has() {
        let time = |hour, minute| NaiveTime::from_hms_opt(hour, minute, 0).unwrap();
        assert_eq!(end_choices(time(9, 0), time(9, 30)).len(), 48);
        let choices = end_choices(time(9, 10), time(9, 55));
        assert_eq!(choices[..3], [time(9, 40), time(9, 55), time(10, 10)]);
        // A whole day later.
        assert_eq!(
            end_choices(time(9, 0), time(9, 0)).last(),
            Some(&time(9, 0))
        );
    }

    #[test]
    fn a_new_meeting_starts_at_the_next_half_hour() {
        let (start, end) = default_window(at(2026, 12, 15, 9, 10), &Utc);
        assert_eq!(start, date(2026, 12, 15).and_hms_opt(9, 30, 0).unwrap());
        assert_eq!(end, date(2026, 12, 15).and_hms_opt(10, 0, 0).unwrap());
        let (start, _) = default_window(at(2026, 12, 15, 9, 30), &Utc);
        assert_eq!(start, date(2026, 12, 15).and_hms_opt(10, 0, 0).unwrap());
    }

    #[test]
    fn the_form_needs_a_title_and_an_earlier_end_is_the_next_day() {
        let values = |subject: &str, start: (u32, u32), end: (u32, u32)| FormValues {
            subject: subject.to_owned(),
            date: date(2026, 12, 15),
            start: NaiveTime::from_hms_opt(start.0, start.1, 0).unwrap(),
            end: NaiveTime::from_hms_opt(end.0, end.1, 0).unwrap(),
            repeat: Repeat::Never,
            repeat_until: None,
            details: " Agenda ".to_owned(),
            show_as: ShowAs::Busy,
            people: Vec::new(),
        };
        assert_eq!(
            draft_from_form(values(" ", (9, 0), (9, 30)), &Utc).unwrap_err(),
            "Add a title."
        );
        let night = draft_from_form(values("Night", (23, 0), (1, 0)), &Utc).unwrap();
        assert_eq!(night.end - night.start, Duration::hours(2));
        let draft = draft_from_form(values(" Sync ", (9, 0), (9, 30)), &Utc).unwrap();
        assert_eq!(draft.subject, "Sync");
        assert_eq!(draft.details, "Agenda");
        assert_eq!(draft.end - draft.start, Duration::minutes(30));
        let late = draft_from_form(values("Late", (23, 30), (0, 0)), &Utc).unwrap();
        assert_eq!(late.end, at(2026, 12, 16, 0, 0));
    }

    #[test]
    fn end_choices_say_how_long() {
        let time = |h, m| NaiveTime::from_hms_opt(h, m, 0).unwrap();
        assert_eq!(
            end_choice_label(time(9, 0), time(9, 30), Clock::Hours24),
            "09:30 (30 min)"
        );
        assert_eq!(
            end_choice_label(time(9, 0), time(10, 0), Clock::Hours24),
            "10:00 (1 h)"
        );
        assert_eq!(
            end_choice_label(time(9, 0), time(10, 30), Clock::Hours24),
            "10:30 (1.5 h)"
        );
        assert_eq!(
            end_choice_label(time(23, 30), time(0, 0), Clock::Hours12),
            "12:00\u{a0}AM (30 min)"
        );
        assert_eq!(time_choices().len(), 48);
    }

    #[test]
    fn each_reminder_phase_shows_once() {
        let meeting = event("a", at(2026, 12, 15, 9, 0), 30);
        let events = vec![meeting.clone()];
        let mut reminders = Reminders::default();
        assert!(reminders.due(&events, at(2026, 12, 15, 8, 54)).is_empty());
        assert_eq!(
            reminders.due(&events, at(2026, 12, 15, 8, 56)),
            vec![(0, Phase::Soon)]
        );
        assert!(reminders.due(&events, at(2026, 12, 15, 8, 58)).is_empty());
        assert_eq!(
            reminders.due(&events, at(2026, 12, 15, 9, 1)),
            vec![(0, Phase::Started)]
        );
        assert!(reminders.due(&events, at(2026, 12, 15, 9, 6)).is_empty());
        assert_eq!(
            reminder_text(
                &meeting,
                Phase::Soon,
                at(2026, 12, 15, 8, 56),
                &Utc,
                Clock::Hours24
            ),
            "09:00 - starts in 4 min"
        );
    }

    #[test]
    fn all_day_and_offline_events_do_not_remind() {
        let mut offline = event("a", at(2026, 12, 15, 9, 0), 30);
        offline.online = false;
        assert_eq!(phase_at(&offline, at(2026, 12, 15, 8, 58)), None);
        let mut declined = event("b", at(2026, 12, 15, 9, 0), 30);
        declined.response = ResponseType::Declined;
        assert_eq!(phase_at(&declined, at(2026, 12, 15, 8, 58)), None);
    }

    #[test]
    fn a_clock_change_day_keeps_meetings_in_their_hour_rows() {
        // Central Europe falls back on 25 October 2026: that day has 25 hours.
        let berlin = chatsvc::ical::resolve_tzid("W. Europe Standard Time").unwrap();
        let day = date(2026, 10, 25);
        let start = berlin
            .from_local_datetime(&day.and_hms_opt(10, 0, 0).unwrap())
            .single()
            .unwrap()
            .with_timezone(&Utc);
        let late = berlin
            .from_local_datetime(&day.and_hms_opt(23, 0, 0).unwrap())
            .single()
            .unwrap()
            .with_timezone(&Utc);
        let events = [event("a", start, 30), event("b", late, 30)];
        let days = days(&events, &[day], &berlin);
        let minutes: Vec<_> = days[0]
            .blocks
            .iter()
            .map(|block| (block.start_minute, block.end_minute))
            .collect();
        assert_eq!(minutes, [(600, 630), (1380, 1410)]);
        let long = event("c", at(2026, 12, 15, 10, 0), 38 * 60);
        assert_eq!(
            time_label(&long, &Utc, Clock::Hours24),
            "Tue 15 Dec 10:00 – Thu 17 Dec 00:00"
        );
    }

    #[test]
    fn a_meeting_across_the_repeated_hour_keeps_its_real_length() {
        // At 03:00 (01:00 UTC) the clock goes back to 02:00.
        let berlin = chatsvc::ical::resolve_tzid("W. Europe Standard Time").unwrap();
        let day = date(2026, 10, 25);
        let block = |minute: u32, length: i64| {
            let events = [event("a", at(2026, 10, 25, 0, minute), length)];
            let block = days(&events, &[day], &berlin)[0].blocks[0].clone();
            (block.start_minute, block.end_minute)
        };
        // 02:30 to 02:15, 02:30 to 02:30, and 02:30 to 03:30, which the hour labels can show.
        assert_eq!(block(30, 45), (150, 195));
        assert_eq!(block(30, 60), (150, 210));
        assert_eq!(block(30, 120), (150, 210));
    }

    #[test]
    fn only_meetings_of_others_can_be_forwarded() {
        let mut meeting = event("a", at(2026, 12, 21, 9, 0), 30);
        assert_eq!(
            forward_choices(&meeting),
            vec![("Forward".to_owned(), false)]
        );
        meeting.response = ResponseType::Organizer;
        assert!(forward_choices(&meeting).is_empty());
        meeting.response = ResponseType::Accepted;
        meeting.cancelled = true;
        assert!(!can_forward(&meeting));
        meeting.cancelled = false;
        meeting.source = chatsvc::CalendarSource::Google;
        assert!(!can_forward(&meeting));
    }

    #[test]
    fn an_occurrence_forwards_itself_or_its_series() {
        let mut meeting = event("occurrence", at(2026, 12, 21, 9, 0), 30);
        meeting.ical_uid = Some("uid".to_owned());
        assert_eq!(
            forward_target(&meeting, true),
            ("occurrence".to_owned(), Some("uid".to_owned()))
        );
        meeting.series_master_id = Some("master".to_owned());
        assert_eq!(
            forward_choices(&meeting),
            vec![
                ("Forward Occurrence".to_owned(), false),
                ("Forward Series".to_owned(), true)
            ]
        );
        assert_eq!(
            forward_target(&meeting, false),
            ("occurrence".to_owned(), None)
        );
        assert_eq!(forward_target(&meeting, true), ("master".to_owned(), None));
    }

    #[test]
    fn the_first_category_with_a_color_paints_the_meeting() {
        let presets = HashMap::from([
            ("Orange category".to_owned(), 1),
            ("Travel".to_owned(), 24),
            ("Odd".to_owned(), 25),
        ]);
        let mut meeting = event("a", at(2026, 12, 21, 9, 0), 30);
        let with = |meeting: &mut CalendarEvent, names: &[&str]| {
            meeting.categories = names.iter().map(|name| (*name).to_owned()).collect();
            category_class(meeting, &presets)
        };
        assert_eq!(
            with(&mut meeting, &["Gone", "Travel", "Orange category"]),
            Some("category-24")
        );
        assert_eq!(with(&mut meeting, &["Orange category"]), Some("category-1"));
        assert_eq!(with(&mut meeting, &["Gone"]), None);
        assert_eq!(with(&mut meeting, &["Odd"]), None);
        assert_eq!(with(&mut meeting, &[]), None);
    }
}
