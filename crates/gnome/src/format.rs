//! Time and name formatting shared by the chat list and the message view.

use crate::i18n::{gettext, tr};
use chrono::{DateTime, Datelike, Local, NaiveDate, Utc};

/// Chat list time: clock time today, weekday within the last week, else the date.
pub fn list_time(at: DateTime<Utc>, now: DateTime<Local>) -> String {
    let local = at.with_timezone(&Local);
    let days = (now.date_naive() - local.date_naive()).num_days();
    if days <= 0 {
        local.format("%H:%M").to_string()
    } else if days == 1 {
        gettext("Yesterday")
    } else if days < 7 {
        local.format("%a").to_string()
    } else if local.year() == now.year() {
        local.format("%-d %b").to_string()
    } else {
        local.format("%-d %b %Y").to_string()
    }
}

pub fn clock(at: DateTime<Utc>) -> String {
    at.with_timezone(&Local).format("%H:%M").to_string()
}

/// A channel post's or reply's time, which names its day as the feed has no day separators:
/// Rusty Teams' `post_time_label`.
pub fn post_time(at: DateTime<Utc>, today: NaiveDate) -> String {
    let local = at.with_timezone(&Local);
    let clock = local.format("%H:%M");
    match (today - local.date_naive()).num_days() {
        ..=0 => clock.to_string(),
        1 => tr!("Yesterday {clock}", clock = clock),
        2..=6 => format!("{} {clock}", local.format("%a")),
        _ if local.year() == today.year() => format!("{} {clock}", local.format("%-d %b")),
        _ => format!("{} {clock}", local.format("%-d %b %Y")),
    }
}

/// Day separator in the message list.
pub fn day_label(day: NaiveDate, today: NaiveDate) -> String {
    match (today - day).num_days() {
        0 => gettext("Today"),
        1 => gettext("Yesterday"),
        2..=6 => day.format("%A").to_string(),
        _ if day.year() == today.year() => day.format("%A, %-d %B").to_string(),
        _ => day.format("%A, %-d %B %Y").to_string(),
    }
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
        assert_eq!(list_time(earlier, now), "09:05");
    }

    #[test]
    fn post_times_name_their_day() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 14).unwrap();
        let at = |day: u32, month: u32, year: i32| {
            Local
                .with_ymd_and_hms(year, month, day, 9, 5, 0)
                .unwrap()
                .with_timezone(&Utc)
        };
        assert_eq!(post_time(at(14, 12, 2026), today), "09:05");
        assert_eq!(post_time(at(13, 12, 2026), today), "Yesterday 09:05");
        assert_eq!(post_time(at(10, 12, 2026), today), "Thu 09:05");
        assert_eq!(post_time(at(2, 3, 2026), today), "2 Mar 09:05");
        assert_eq!(post_time(at(2, 3, 2025), today), "2 Mar 2025 09:05");
    }

    #[test]
    fn one_line_collapses_whitespace() {
        assert_eq!(one_line("a\n\n b\tc "), "a b c");
    }
}
