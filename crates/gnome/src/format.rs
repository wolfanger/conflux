//! Times, dates and names as the app shows them: the clock follows GNOME's 12/24-hour setting,
//! the names of days and months the region format (`LC_TIME`; Settings › System › Region &
//! Language › Formats), which can be another language than the app's, and decimals its separator
//! (`LC_NUMERIC`). Never for what is sent to
//! Teams or stored.

use std::ffi::CStr;
use std::fmt::Display;

use crate::i18n::{gettext, pgettext, tr};
use chrono::{DateTime, Datelike, Local, NaiveDate, NaiveTime, Timelike, Utc};
use gtk::gio;
use gtk::gio::prelude::*;
use gtk::glib;

const INTERFACE_SCHEMA: &str = "org.gnome.desktop.interface";
const CLOCK_FORMAT: &str = "clock-format";

thread_local! {
    /// GNOME's interface settings; none on a desktop without them.
    static INTERFACE: Option<gio::Settings> = gio::SettingsSchemaSource::default()
        .and_then(|source| source.lookup(INTERFACE_SCHEMA, true))
        .filter(|schema| schema.has_key(CLOCK_FORMAT))
        .map(|_| gio::Settings::new(INTERFACE_SCHEMA));
}

/// How GNOME shows the time of day: Settings › System › Date & Time › Time Format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Clock {
    Hours12,
    Hours24,
}

impl Clock {
    /// The setting as it is now; 24 hours on a desktop that has none.
    pub fn current() -> Clock {
        INTERFACE.with(|settings| {
            settings.as_ref().map_or(Clock::Hours24, |settings| {
                Clock::from_setting(&settings.string(CLOCK_FORMAT))
            })
        })
    }

    fn from_setting(value: &str) -> Clock {
        if value == "12h" {
            Clock::Hours12
        } else {
            Clock::Hours24
        }
    }

    /// Calls the handler whenever the setting changes, for as long as the app runs.
    pub fn connect_changed(handler: impl Fn() + 'static) {
        INTERFACE.with(|settings| {
            if let Some(settings) = settings {
                settings.connect_changed(Some(CLOCK_FORMAT), move |_, _| handler());
            }
        });
    }

    /// "17:30" or "5:30 PM".
    pub fn time(self, time: NaiveTime) -> String {
        match self {
            // Translators: a time on a 12-hour clock as g_date_time_format() takes it, "5:30 PM".
            // The space is a no-break space.
            Clock::Hours12 => written(time, &pgettext("time", "%-I:%M\u{a0}%p"), "%-I:%M\u{a0}%p"),
            // Translators: a time on a 24-hour clock as g_date_time_format() takes it, "17:30".
            Clock::Hours24 => written(time, &pgettext("time", "%H:%M"), "%H:%M"),
        }
    }

    /// A full hour beside the calendar's grid: "17:00" or "5 PM".
    pub fn hour(self, hour: u32) -> String {
        let time = NaiveTime::from_hms_opt(hour, 0, 0).unwrap_or_default();
        match self {
            // Translators: a full hour on a 12-hour clock as g_date_time_format() takes it, "5 PM".
            // The space is a no-break space.
            Clock::Hours12 => written(time, &pgettext("time", "%-I\u{a0}%p"), "%-I\u{a0}%p"),
            Clock::Hours24 => self.time(time),
        }
    }
}

/// `value` in GLib's date format, with the names of days and months of the region format.
/// `untranslated` stands in for a translated format GLib cannot read.
fn written(value: impl Into<Moment>, format: &str, untranslated: &str) -> String {
    let Moment(day, time) = value.into();
    // UTC, so no change of the clocks moves it: it carries a local date or time as it is.
    glib::DateTime::from_utc(
        day.year(),
        day.month() as i32,
        day.day() as i32,
        time.hour() as i32,
        time.minute() as i32,
        f64::from(time.second()),
    )
    .and_then(|moment| {
        moment
            .format(format)
            .or_else(|_| moment.format(untranslated))
    })
    .map(Into::into)
    .unwrap_or_default()
}

/// A date (at midnight) or a time (on any day) for [`written`].
struct Moment(NaiveDate, NaiveTime);

impl From<NaiveDate> for Moment {
    fn from(day: NaiveDate) -> Self {
        Moment(day, NaiveTime::MIN)
    }
}

impl From<NaiveTime> for Moment {
    fn from(time: NaiveTime) -> Self {
        Moment(NaiveDate::default(), time)
    }
}

/// "Tuesday"
pub fn weekday(day: NaiveDate) -> String {
    written(day, "%A", "%A")
}

/// "Tue"
pub fn weekday_short(day: NaiveDate) -> String {
    written(day, "%a", "%a")
}

/// "Tue 15"
pub fn weekday_and_day(day: NaiveDate) -> String {
    // Translators: a date as g_date_time_format() takes it, "Tue 15".
    written(day, &pgettext("date", "%a %-d"), "%a %-d")
}

/// "15 Dec"
pub fn date_short(day: NaiveDate) -> String {
    // Translators: a date as g_date_time_format() takes it, "15 Dec".
    written(day, &pgettext("date", "%-d %b"), "%-d %b")
}

/// "15 Dec 2026"
pub fn date_short_with_year(day: NaiveDate) -> String {
    // Translators: a date as g_date_time_format() takes it, "15 Dec 2026".
    written(day, &pgettext("date", "%-d %b %Y"), "%-d %b %Y")
}

/// "Tue 15 Dec"
pub fn day_short(day: NaiveDate) -> String {
    // Translators: a date as g_date_time_format() takes it, "Tue 15 Dec".
    written(day, &pgettext("date", "%a %-d %b"), "%a %-d %b")
}

/// "Tue 15 December 2026"
pub fn day_with_year(day: NaiveDate) -> String {
    // Translators: a date as g_date_time_format() takes it, "Tue 15 December 2026".
    written(day, &pgettext("date", "%a %-d %B %Y"), "%a %-d %B %Y")
}

/// "Tuesday, 15 December"
pub fn day_long(day: NaiveDate) -> String {
    // Translators: a date as g_date_time_format() takes it, "Tuesday, 15 December".
    written(day, &pgettext("date", "%A, %-d %B"), "%A, %-d %B")
}

/// "Tuesday, 15 December 2026"
pub fn day_long_with_year(day: NaiveDate) -> String {
    // Translators: a date as g_date_time_format() takes it, "Tuesday, 15 December 2026".
    written(day, &pgettext("date", "%A, %-d %B %Y"), "%A, %-d %B %Y")
}

/// "15 December"
pub fn date_long(day: NaiveDate) -> String {
    // Translators: a date as g_date_time_format() takes it, "15 December".
    written(day, &pgettext("date", "%-d %B"), "%-d %B")
}

/// "15 December 2026"
pub fn date_long_with_year(day: NaiveDate) -> String {
    // Translators: a date as g_date_time_format() takes it, "15 December 2026".
    written(day, &pgettext("date", "%-d %B %Y"), "%-d %B %Y")
}

/// "December 2026"
pub fn month(day: NaiveDate) -> String {
    // Translators: a month as g_date_time_format() takes it, "December 2026". %OB is the month's
    // name as it stands alone.
    written(day, &pgettext("date", "%OB %Y"), "%OB %Y")
}

/// Chat list time: clock time today, weekday within the last week, else the date.
pub fn list_time(at: DateTime<Utc>, now: DateTime<Local>, clock: Clock) -> String {
    let local = at.with_timezone(&Local);
    let day = local.date_naive();
    match (now.date_naive() - day).num_days() {
        ..=0 => clock.time(local.time()),
        1 => gettext("Yesterday"),
        2..=6 => weekday_short(day),
        _ if day.year() == now.year() => date_short(day),
        _ => date_short_with_year(day),
    }
}

/// The time of day where you are.
pub fn time(at: DateTime<Utc>, clock: Clock) -> String {
    clock.time(at.with_timezone(&Local).time())
}

/// A channel post's or reply's time, which names its day as the feed has no day separators:
/// Rusty Teams' `post_time_label`.
pub fn post_time(at: DateTime<Utc>, today: NaiveDate, clock: Clock) -> String {
    let day = local_day(at);
    let clock = time(at, clock);
    let day = match (today - day).num_days() {
        ..=0 => return clock,
        1 => return tr!("Yesterday {clock}", clock = clock),
        2..=6 => weekday_short(day),
        _ if day.year() == today.year() => date_short(day),
        _ => date_short_with_year(day),
    };
    format!("{day} {clock}")
}

/// Day separator in the message list, and the day a recording's label begins with.
pub fn day_label(day: NaiveDate, today: NaiveDate) -> String {
    match (today - day).num_days() {
        0 => gettext("Today"),
        1 => gettext("Yesterday"),
        2..=6 => capitalized(&weekday(day)),
        _ if day.year() == today.year() => capitalized(&day_long(day)),
        _ => capitalized(&day_long_with_year(day)),
    }
}

/// `text` with a capital first letter, for a heading of its own: many languages write the names
/// of days and months in lower case.
pub fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// A number written with a point ("5.3") as it is shown: with the decimal separator of the
/// region format (`LC_NUMERIC`).
pub fn decimal(number: impl Display) -> String {
    with_separator(&number.to_string(), &decimal_separator())
}

fn with_separator(number: &str, separator: &str) -> String {
    number.replace('.', separator)
}

fn decimal_separator() -> String {
    // SAFETY: nl_langinfo returns a C string that stays until the locale changes, which happens
    // only before the app starts threads (`i18n::init`) and in GTK's start; it is copied here.
    let separator = unsafe { CStr::from_ptr(libc::nl_langinfo(libc::RADIXCHAR)) };
    separator
        .to_str()
        .ok()
        .filter(|separator| !separator.is_empty())
        .unwrap_or(".")
        .to_owned()
}

pub fn local_day(at: DateTime<Utc>) -> NaiveDate {
    at.with_timezone(&Local).date_naive()
}

/// One line of preview text: newlines collapsed so the label never grows.
pub fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn day_labels() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 14).unwrap();
        assert_eq!(day_label(today, today), "Today");
        assert_eq!(day_label(today.pred_opt().unwrap(), today), "Yesterday");
        let older = NaiveDate::from_ymd_opt(2025, 3, 2).unwrap();
        assert_eq!(day_label(older, today), "Sunday, 2 March 2025");
    }

    #[test]
    fn list_time_today_is_a_clock() {
        let now = Local.with_ymd_and_hms(2026, 12, 14, 15, 0, 0).unwrap();
        let earlier = Local
            .with_ymd_and_hms(2026, 12, 14, 9, 5, 0)
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(list_time(earlier, now, Clock::Hours24), "09:05");
        assert_eq!(list_time(earlier, now, Clock::Hours12), "9:05\u{a0}AM");
        let days_ago =
            |days| list_time(earlier - chrono::Duration::days(days), now, Clock::Hours12);
        assert_eq!(days_ago(1), "Yesterday");
        assert_eq!(days_ago(6), "Tue");
        assert_eq!(days_ago(7), "7 Dec");
        assert_eq!(days_ago(365), "14 Dec 2025");
    }

    #[test]
    fn post_times_name_their_day() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 14).unwrap();
        let post = |day: u32, month: u32, year: i32| {
            let at = Local.with_ymd_and_hms(year, month, day, 9, 5, 0).unwrap();
            post_time(at.with_timezone(&Utc), today, Clock::Hours24)
        };
        assert_eq!(post(14, 12, 2026), "09:05");
        assert_eq!(post(13, 12, 2026), "Yesterday 09:05");
        assert_eq!(post(10, 12, 2026), "Thu 09:05");
        assert_eq!(post(2, 3, 2026), "2 Mar 09:05");
        assert_eq!(post(2, 3, 2025), "2 Mar 2025 09:05");
    }

    /// Midnight is 12 AM and noon 12 PM on a 12-hour clock.
    #[test]
    fn both_clocks_name_midnight_and_noon() {
        let shown = |hour, minute| {
            let time = NaiveTime::from_hms_opt(hour, minute, 0).unwrap();
            (Clock::Hours24.time(time), Clock::Hours12.time(time))
        };
        let pair = |a: &str, b: &str| (a.to_owned(), b.replace(' ', "\u{a0}"));
        assert_eq!(shown(0, 0), pair("00:00", "12:00 AM"));
        assert_eq!(shown(0, 5), pair("00:05", "12:05 AM"));
        assert_eq!(shown(9, 30), pair("09:30", "9:30 AM"));
        assert_eq!(shown(12, 0), pair("12:00", "12:00 PM"));
        assert_eq!(shown(17, 30), pair("17:30", "5:30 PM"));
        assert_eq!(shown(23, 59), pair("23:59", "11:59 PM"));
    }

    #[test]
    fn full_hours_are_short_on_a_12_hour_clock() {
        let hours = |clock: Clock| [0, 9, 12, 17].map(|hour| clock.hour(hour));
        assert_eq!(hours(Clock::Hours24), ["00:00", "09:00", "12:00", "17:00"]);
        assert_eq!(
            hours(Clock::Hours12),
            ["12\u{a0}AM", "9\u{a0}AM", "12\u{a0}PM", "5\u{a0}PM"]
        );
    }

    #[test]
    fn only_12h_is_a_12_hour_clock() {
        assert_eq!(Clock::from_setting("12h"), Clock::Hours12);
        assert_eq!(Clock::from_setting("24h"), Clock::Hours24);
        assert_eq!(Clock::from_setting(""), Clock::Hours24);
    }

    #[test]
    fn a_format_glib_cannot_read_falls_back() {
        let day = NaiveDate::from_ymd_opt(2026, 12, 15).unwrap();
        assert_eq!(written(day, "%-d %Q", "%-d %b"), "15 Dec");
        assert_eq!(month(day), "December 2026");
    }

    #[test]
    fn decimals_take_the_separator_of_the_locale() {
        assert_eq!(with_separator("5.3", ","), "5,3");
        assert_eq!(with_separator("12", ","), "12");
        assert_eq!(decimal(1.5), with_separator("1.5", &decimal_separator()));
    }

    #[test]
    fn headings_begin_with_a_capital() {
        assert_eq!(
            capitalized("marted\u{ec} 15 dicembre"),
            "Marted\u{ec} 15 dicembre"
        );
        assert_eq!(capitalized("\u{e9}t\u{e9}"), "\u{c9}t\u{e9}");
        assert_eq!(capitalized(""), "");
    }

    #[test]
    fn one_line_collapses_whitespace() {
        assert_eq!(one_line("a\n\n b\tc "), "a b c");
    }
}
